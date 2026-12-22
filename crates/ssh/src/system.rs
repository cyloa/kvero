//! The `via = "system"` fallback: the system `ssh -W host:port` carries one stream over its
//! stdin and stdout, for whatever OpenSSH can do and the built-in client cannot (ProxyCommand,
//! hardware keys, GSSAPI, …). Each stream is an ssh process of its own, and no port is opened
//! on this machine: nothing another local process could take or connect to.
//!
//! On Unix that is the portable OpenSSH. On Windows it is Microsoft's port (`ssh.exe`, from
//! Windows' optional feature, often 8.x or 9.x), which reads a few things of its own way
//! ([`Flavor`]): it starts a jump host's ssh without a shell, takes `\` in an `Include` for a
//! folder separator, and has no `ControlMaster`. ssh runs in batch mode on both, so it never
//! asks anything (no terminal, no `SSH_ASKPASS`); what it needs comes from its settings and
//! the agent.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use kvero_platform::paths;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadBuf};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::SshConfig;
use crate::profile::{self, HopName, SshAuth, SshEnv, SshOptions, SshProfile};
use crate::{Cause, HostKeyError, SshError, Unreached};

/// Which OpenSSH the system ssh is, where they read the forward's config or command line
/// differently. A value rather than a `cfg`, so that the tests of each system's form run on
/// every system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavor {
    /// The portable OpenSSH of Unix.
    Unix,
    /// Win32-OpenSSH, Microsoft's port to Windows.
    Windows,
}

/// The system ssh of this system.
const FLAVOR: Flavor = if cfg!(windows) { Flavor::Windows } else { Flavor::Unix };

/// How the system ssh's version reads the values of the forward's config, where OpenSSH
/// changed it. Windows' ssh follows the upstream version it is built from (`OpenSSH_for_Windows_8.1p1`,
/// the one Windows 10 installs, reads as 8.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Syntax {
    /// `UserKnownHostsFile` expands `%` tokens (and `${…}` and `~`): from OpenSSH 8.4, whose
    /// release notes say "add %-TOKEN, environment variable and tilde expansion to the
    /// UserKnownHostsFile directive". Before, the path is taken as it is, so a `%` doubled for
    /// the expansion would name another file.
    known_hosts_tokens: bool,
    /// A quoted argument takes `\` as an escape (`\"`, `\\`): from OpenSSH 8.7, whose new config
    /// parser "uses more shell-like rules for quotes, space and escape characters" (`readconf.c`
    /// splits arguments with `argv_split`). Before, `strdelim` in `misc.c` ends a quoted
    /// argument at the next `"` and keeps every `\` as it is.
    quote_escapes: bool,
}

impl Syntax {
    /// OpenSSH 8.7 and later, and what an ssh whose version cannot be told is taken for.
    const CURRENT: Syntax = Syntax { known_hosts_tokens: true, quote_escapes: true };
    /// OpenSSH before 8.4.
    const OLDEST: Syntax = Syntax { known_hosts_tokens: false, quote_escapes: false };

    /// The syntax of OpenSSH `version` (major, minor); [`Syntax::CURRENT`] for `None`.
    fn of(version: Option<(u32, u32)>) -> Syntax {
        match version {
            Some(v) => Syntax { known_hosts_tokens: v >= (8, 4), quote_escapes: v >= (8, 7) },
            None => Syntax::CURRENT,
        }
    }
}

/// The OpenSSH version in what `ssh -V` prints: `OpenSSH_9.6p1 Ubuntu-3ubuntu13, OpenSSL …`,
/// or Windows' `OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2`. `None` for anything else.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let rest = text.split_once("OpenSSH_")?.1;
    let rest = rest.strip_prefix("for_Windows_").unwrap_or(rest);
    let (major, rest) = rest.split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The version of the ssh at `program`, from `ssh -V`, asked once per program while the app
/// runs. `None` when it cannot be told: the program does not run, or it is not OpenSSH.
async fn ssh_version(program: &Path) -> Option<(u32, u32)> {
    static KNOWN: Mutex<Vec<(PathBuf, (u32, u32))>> = Mutex::new(Vec::new());
    if let Some((_, v)) = KNOWN.lock().ok()?.iter().find(|(p, _)| p == program) {
        return Some(*v);
    }
    let mut std_cmd = std::process::Command::new(program);
    kvero_platform::process::hide_console(&mut std_cmd);
    let mut cmd = Command::from(std_cmd);
    cmd.arg("-V").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await.ok()?.ok()?;
    // ssh prints its version to stderr.
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    let version = parse_version(&text);
    match version {
        Some(v) => KNOWN.lock().ok()?.push((program.to_owned(), v)),
        None => log::debug!("the version of {} is not known from `-V`: {}", program.display(), text.trim()),
    }
    version
}

/// The syntax to write the forward's config and key option in for `profile` ([`Syntax`]). The
/// system ssh is asked for its version only when that changes them: a path with a `%`, `\` or
/// `"` in a value where the versions read it differently. Most paths on Unix have none.
async fn syntax_for(env: &SshEnv, profile: &SshProfile) -> Syntax {
    let written = |s: Syntax| (forward_config(env, profile, s), identity_value(profile, s));
    if written(Syntax::CURRENT) == written(Syntax::OLDEST) {
        return Syntax::CURRENT;
    }
    Syntax::of(ssh_version(&env.ssh_program).await)
}

/// The profile's key file as the value of an `IdentityFile` option, `None` without one.
fn identity_value(profile: &SshProfile, syntax: Syntax) -> Result<Option<String>, String> {
    match &profile.auth {
        SshAuth::KeyFile { path, .. } => Ok(Some(config_value(path, syntax)?)),
        _ => Ok(None),
    }
}

/// What an authentication error of the system ssh lists under "Tried": ssh does not say what it
/// offered at the log level its messages are kept at, only that it never asks for anything.
const TRIED: &str = "what the system ssh's settings give it (in batch mode: no password, no questions)";

/// The error of a system ssh that ended before its channel to `target` opened, from `messages`,
/// what it said, and `progress`: the variant the built-in client fails with at the stage ssh's
/// words name, so that callers match one set of errors. ssh names what failed only in its own
/// words; where nothing more exact can be read from them, they are the reason. A host key it
/// does not trust (unknown in batch mode, changed or revoked, also a jump host's), a login
/// refused, a name it cannot resolve, a channel the SSH host or a jump host could not open, an
/// SSH host it cannot reach; anything else is the session's. `hops` are the SSH host and its
/// jump hosts ([`profile::hop_names`]), never empty.
fn failure(hops: &[HopName], target: &str, messages: String, progress: Progress) -> SshError {
    let ssh_host = hops[0].label.clone();
    let says = |text: &str| messages.contains(text);
    let line_with = |text: &str| messages.lines().find(|l| l.contains(text));
    if says("Host key verification failed") {
        return HostKeyError::Unverified { ssh_host, reason: messages }.into();
    }
    if says("Permission denied") || says("Too many authentication failures") {
        // ssh names the hop that refused the login, "me@gw: Permission denied (publickey).", and
        // the methods the server takes.
        let denied = line_with(": Permission denied (").and_then(|l| l.split_once(": Permission denied ("));
        let ssh_host = denied.and_then(|(who, _)| hops.iter().find(|h| h.user_host() == who)).map_or(ssh_host, |h| h.label.clone());
        let server_methods = denied
            .and_then(|(_, rest)| rest.split_once(')'))
            .map(|(methods, _)| methods.split(',').filter(|m| !m.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        return SshError::Auth { ssh_host, tried: vec![TRIED.to_owned()], server_methods, detail: Some(messages) };
    }
    if says("Could not resolve hostname") {
        // "ssh: Could not resolve hostname gw.example: Name or service not known", for the SSH
        // host or a jump host.
        let named = line_with("Could not resolve hostname ").and_then(|l| l.split_once("Could not resolve hostname ")?.1.split_once(": "));
        return match named {
            Some((host, reason)) => SshError::Dns { host: host.to_owned(), reason: reason.trim().to_owned() },
            None => SshError::Dns { host: hops[0].host.clone(), reason: messages },
        };
    }
    if let Some(line) = line_with("open failed") {
        let reason = line.split_once("open failed: ").map_or(line, |(_, r)| r.trim()).to_owned();
        // Once ssh is logged in to the SSH host, the channel is its own to the target. Before,
        // it is a jump host's to the next hop: ssh does not say which jump host's when there
        // are several, so the nearest is named, and the reason says so.
        // "connect failed" is the SSH host's: it could not reach the address; anything else
        // ("administratively prohibited") is its own refusal.
        let reached = !reason.starts_with("connect failed");
        if progress.authenticated {
            let unreached = (!reached).then_some(Unreached::Target);
            return SshError::Channel { ssh_host, target: target.to_owned(), reason, unreached };
        }
        if let [next, jump, before @ ..] = hops {
            let reason = if before.is_empty() { reason } else { format!("{reason} (from this jump host or one before it: ssh does not say which)") };
            let unreached = (!reached).then(|| Unreached::Ssh(next.profile.clone()));
            return SshError::Channel { ssh_host: jump.label.clone(), target: next.address(), reason, unreached };
        }
    }
    // "ssh: connect to host gw.example port 22: Connection refused".
    let unreachable = line_with("connect to host ").and_then(|l| {
        let (host, rest) = l.split_once("connect to host ")?.1.split_once(" port ")?;
        let (port, reason) = rest.split_once(": ")?;
        Some((host, port.parse().ok()?, reason))
    });
    if let Some((host, port, reason)) = unreachable {
        // ssh does not say which of its hops this was: the stream's profile stands for them all.
        return SshError::Tcp {
            host: host.to_owned(),
            port,
            reason: reason.trim().to_owned(),
            profile: hops[0].profile.clone(),
            cause: Cause::in_words(reason),
        };
    }
    SshError::Session { ssh_host, reason: messages }
}

/// One stream to the target: what is written goes to the stdin of a running `ssh -W`, and its
/// stdout is what the target sends back. Dropping it stops the process.
pub(crate) struct SystemStream {
    /// `None` once the stream was shut down for writing: ssh then sees the end of its input
    /// and passes it on to the target, as a TCP connection's shutdown would.
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    _child: Child,
}

impl AsyncRead for SystemStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for SystemStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().stdin {
            Some(stdin) => Pin::new(stdin).poll_write(cx, data),
            None => Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "the stream was shut down for writing"))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().stdin {
            Some(stdin) => Pin::new(stdin).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Some(stdin) = &mut this.stdin {
            ready!(Pin::new(stdin).poll_flush(cx))?;
        }
        // A pipe ends only when it is closed.
        this.stdin = None;
        Poll::Ready(Ok(()))
    }
}

/// The ssh_config written for one forward ([`forward_config`]), a private file in the
/// runtime folder. Each jump host's ssh reads it when it starts, which is before the channel to
/// the target opens, so it is removed as soon as the channel is open, or when the start fails.
/// A file left by a process that ended before that (a crash or a kill) is removed when the next
/// forward writes its own.
struct TempConfig {
    path: PathBuf,
    /// Tells another instance that the file is in use until it is removed
    /// ([`paths::owned_file`]).
    _held: paths::Held,
}

impl TempConfig {
    /// Writes `text` into a new file in `dir` (`ssh-<process>-<n>.conf`), which is made private
    /// to the user first, after removing those a process that is gone left there.
    fn create_in(dir: &Path, text: &str) -> io::Result<TempConfig> {
        paths::create_private_dir(dir)?;
        let (path, mut file) = paths::owned_file(dir, "ssh-", ".conf", true)?;
        let written = file.write_all(text.as_bytes());
        // Removed again when the write failed.
        let config = TempConfig { path, _held: paths::Held::new(file) };
        written.map(|()| config)
    }
}

impl Drop for TempConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The config the system ssh runs with: BatchMode and the `INFO` log level for every host, so
/// the jump hosts' ssh never asks on a terminal and never says what only the forward's own ssh
/// is to say ([`Said`]); each jump host's key file; then the user's ssh_config, included; then
/// the known_hosts files for every host. ssh takes the first value it finds for an option, so
/// BatchMode, the log level and the keys come before the user's settings, and the known_hosts
/// files after them: a host the user's ssh_config gives a `UserKnownHostsFile` or a
/// `GlobalKnownHostsFile` is checked against those, any other against ours and the machine's
/// files of the environment, the same files the built-in client checks ([`crate::config`]).
/// The machine's files are named even where they are ssh's own default, so that both backends
/// read the same list on every system.
///
/// Windows' ssh has no `ControlMaster`: a user's ssh_config shared with a Unix machine may ask
/// for one, with a `ControlPath` that is no path on Windows, and its ssh then fails or warns
/// on every start. There every host gets neither, ahead of the user's settings.
///
/// Values are written in `syntax`, the system ssh's version's ([`Syntax`]).
fn forward_config(env: &SshEnv, profile: &SshProfile, syntax: Syntax) -> Result<String, String> {
    forward_config_for(env, profile, FLAVOR, syntax)
}

/// [`forward_config`] for the system ssh `flavor`.
fn forward_config_for(env: &SshEnv, profile: &SshProfile, flavor: Flavor, syntax: Syntax) -> Result<String, String> {
    let mut out = String::from("# Written by Kvero for one system ssh forward, and removed once its channel is open.\n");
    out.push_str("BatchMode yes\n");
    out.push_str("LogLevel INFO\n");
    out.push_str("ServerAliveInterval 30\n");
    if flavor == Flavor::Windows {
        out.push_str("ControlMaster no\nControlPath none\n");
    }
    for j in profile.jumps() {
        match &j.auth {
            SshAuth::Password { .. } => {
                return Err(format!(
                    "the jump host \"{}\" logs in with a password, which the system ssh cannot \
                     ask for; use a key or the agent there, or the built-in client",
                    j.name
                ));
            }
            SshAuth::KeyFile { path, .. } => {
                // The jump hosts' ssh is started for the host as the profile names it.
                out.push_str(&format!("Host {}\n  IdentityFile {}\n  IdentitiesOnly yes\n", j.host, config_value(path, syntax)?));
            }
            SshAuth::Agent | SshAuth::Default => {}
        }
    }
    if let Some(user) = env.ssh_config.as_deref().filter(|c| c.exists()) {
        out.push_str(&format!("Host *\nInclude {}\n", include_value(user, flavor, syntax)?));
    }
    let global = if env.global_known_hosts.is_empty() {
        "none".to_owned()
    } else {
        let files: Result<Vec<String>, String> = env.global_known_hosts.iter().map(|p| quoted(utf8(p)?, Percent::AsItIs, syntax)).collect();
        files?.join(" ")
    };
    // `%` tokens are expanded in `UserKnownHostsFile` only from 8.4 on ([`Syntax`]).
    let percent = if syntax.known_hosts_tokens { Percent::Doubled } else { Percent::AsItIs };
    let user = quoted(utf8(&env.known_hosts)?, percent, syntax)?;
    out.push_str(&format!("Host *\nUserKnownHostsFile {user}\nGlobalKnownHostsFile {global}\n"));
    Ok(out)
}

/// The user's ssh_config as the argument of `Include`, which ssh passes through glob(3):
/// there `*`, `?` and `[…]` are patterns and `\` takes the next character as it is. Each of
/// them is escaped, so that the argument names this one file; otherwise a `[1]` or `\` in the
/// path matched nothing and the user's config was dropped without a word, and a `*` could
/// pull in a sibling folder's config.
///
/// A `%` is written as the set `[%%]`, which every OpenSSH reads as one `%`. Since 9.9, ssh
/// expands `%` tokens in `Include` before the glob, so `%%` is a `%` there and a lone `%` a
/// token, which ends ssh at once (`%/`) or names another path (`%d`). Before 9.9 it expands
/// none, so `%%` stays two and the config was dropped without a word. `[%%]` is the set of
/// `%` either way: after the expansion `[%]`, without it `%` twice.
///
/// Windows' ssh turns every `\` of the argument into `/` before the glob, so there `\` is a
/// folder separator and cannot escape anything. Its path is written with `/`, which it reads
/// the same, and `*`, `?` and `[` each as a set of itself (`[*]`), as `%` is; a `]` outside a
/// set is itself already. (A path on Windows holds no `*` or `?`, but a `[` it may.)
///
/// The escaping `\` of the Unix form reaches the glob as written in every `syntax`
/// ([`quoted`]).
fn include_value(path: &Path, flavor: Flavor, syntax: Syntax) -> Result<String, String> {
    let s = utf8(path)?;
    let mut glob = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match (flavor, c) {
            (Flavor::Unix, '*' | '?' | '[' | ']' | '\\') => {
                glob.push('\\');
                glob.push(c);
            }
            (Flavor::Windows, '\\') => glob.push('/'),
            (Flavor::Windows, '*' | '?' | '[') => {
                glob.push('[');
                glob.push(c);
                glob.push(']');
            }
            // Doubled to `[%%]` by `quoted`.
            (_, '%') => glob.push_str("[%]"),
            (_, c) => glob.push(c),
        }
    }
    quoted(&glob, Percent::Doubled, syntax)
}

/// A path as one ssh_config argument of an option that expands `%` tokens in every OpenSSH
/// (`IdentityFile`), in `syntax` (see [`quoted`]).
fn config_value(path: &Path, syntax: Syntax) -> Result<String, String> {
    quoted(utf8(path)?, Percent::Doubled, syntax)
}

/// What [`quoted`] does with a `%`: double it for an option whose `%` tokens ssh expands
/// (`IdentityFile`, `UserKnownHostsFile` from 8.4), so that it stays a `%`; leave it for one
/// whose tokens ssh does not expand (`GlobalKnownHostsFile`, `UserKnownHostsFile` before
/// 8.4), which would keep the second `%`.
#[derive(Clone, Copy)]
enum Percent {
    Doubled,
    AsItIs,
}

/// The path as text. ssh_config is text, and a path that is not UTF-8 would have to be
/// changed to be written there, which makes it another path; it is refused instead.
fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("the path {} cannot be given to the system ssh: it is not valid UTF-8", path.display()))
}

/// `s` as one ssh_config argument: in double quotes, and `%` as `percent` says. An ssh that
/// reads `\` escapes in quotes ([`Syntax::quote_escapes`]) gets `"` and `\` escaped; an older
/// one reads the text up to the next `"` as it is, so there `\` is written as it is and a `"`
/// cannot be written at all. `${…}` cannot be written so that ssh does not read it as an
/// environment variable, so such a path is refused, as is a line break.
fn quoted(s: &str, percent: Percent, syntax: Syntax) -> Result<String, String> {
    if s.contains("${") || s.contains(['\n', '\r']) {
        return Err(format!("the path {s} cannot be given to the system ssh (it holds \"${{\" or a line break)"));
    }
    if !syntax.quote_escapes && s.contains('"') {
        return Err(format!("the path {s} cannot be given to the system ssh: before OpenSSH 8.7, ssh_config cannot quote a \""));
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' if syntax.quote_escapes => {
                out.push('\\');
                out.push(c);
            }
            '%' if matches!(percent, Percent::Doubled) => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

/// Whether `s` reads the same to a POSIX shell and to ssh's `%` tokens: no spaces, quotes,
/// `$`, `%` or other characters either would take apart.
fn shell_plain(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+@,=:".contains(c))
}

/// Whether the path `s` can be written unquoted into the command the system ssh `flavor` starts
/// a jump host's ssh with, as `-F <path>`. The portable OpenSSH runs that command through the
/// shell ([`shell_plain`]). Windows' runs it without one, splitting it into arguments as
/// Windows programs do, where a space or a quote would part the path and a `\` is plain; it
/// reads `%` tokens in it too. The path is allowed what [`shell_plain`] allows, and on Windows
/// `\` and the `~` of a short (8.3) name, which [`paths::runtime_dir`] gives a profile
/// folder with a space in it.
fn command_plain(s: &str, flavor: Flavor) -> bool {
    match flavor {
        Flavor::Unix => shell_plain(s),
        Flavor::Windows => !s.is_empty() && s.split(['\\', '~']).all(|part| part.is_empty() || shell_plain(part)),
    }
}

/// The log level the forward's own ssh is given on its command line, which the jump hosts'
/// ssh does not see: the lowest at which ssh says that its channel to the target is open.
const LOG_LEVEL: &str = "LogLevel=DEBUG2";

/// What the forward's ssh has said so far about its progress, from its debug lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Progress {
    /// It is logged in to the SSH host ("Authenticated to …"), so a channel that failed from
    /// here on is its own channel to the target, not a jump host's to the next hop.
    authenticated: bool,
    /// Its channel to the target is open: through its own connection ("channel 0: open
    /// confirm …"), or through the `ControlMaster` connection of the user's ssh_config
    /// ("master session id: …").
    open: bool,
}

impl Progress {
    /// `self` after `line`.
    fn after(mut self, line: &str) -> Progress {
        self.authenticated |= line.starts_with("Authenticated to ");
        self.open |= is_debug(line) && (line.contains(": open confirm ") || line.contains(": master session id: "));
        self
    }
}

/// A debug line, which is for [`Progress`] only and never part of an error text.
fn is_debug(line: &str) -> bool {
    ["debug1: ", "debug2: ", "debug3: "].iter().any(|p| line.starts_with(p))
}

/// What the system ssh writes to stderr, read as it comes: its messages for an error text, and
/// its [`Progress`]. The reader keeps going for as long as ssh runs, so that ssh never blocks
/// on a full pipe.
struct Said {
    messages: Arc<Mutex<String>>,
    progress: watch::Receiver<Progress>,
    reader: JoinHandle<()>,
}

impl Said {
    /// How much of ssh's messages is kept for an error text.
    const KEEP: usize = 16 * 1024;

    fn read(pipe: ChildStderr) -> Said {
        let messages = Arc::new(Mutex::new(String::new()));
        let (tx, progress) = watch::channel(Progress::default());
        let buf = messages.clone();
        let reader = tokio::spawn(async move {
            // Read as bytes: a line that is not UTF-8 (a path, a server's words) must not end
            // the reading, or ssh dies of a broken pipe at its next line.
            let mut pipe = BufReader::new(pipe);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                if !matches!(pipe.read_until(b'\n', &mut raw).await, Ok(n) if n > 0) {
                    break;
                }
                let text = String::from_utf8_lossy(&raw);
                let line = text.trim_end_matches(['\n', '\r']);
                tx.send_if_modified(|p| {
                    let next = p.after(line);
                    std::mem::replace(p, next) != next
                });
                if is_debug(line) {
                    continue;
                }
                if let Ok(mut b) = buf.lock()
                    && b.len() < Self::KEEP
                {
                    b.push_str(line);
                    b.push('\n');
                }
            }
        });
        Said { messages, progress, reader }
    }

    /// Waits until ssh says that its channel is open; never, when it ends without saying so.
    async fn opened(&mut self) {
        if self.progress.wait_for(|p| p.open).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Everything ssh said, once it has ended: the reader catches its last lines first. A jump
    /// host's ssh may keep the pipe open a moment longer, so this waits a second at most.
    async fn finished(&mut self) -> (String, Progress) {
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        (self.messages(), *self.progress.borrow())
    }

    fn messages(&self) -> String {
        self.messages.lock().map(|s| s.trim().to_owned()).unwrap_or_default()
    }
}

/// How the start of a forward ended.
enum Start {
    Open,
    Exited(io::Result<std::process::ExitStatus>),
    TimedOut,
}

/// Starts `ssh -W` to `host:port` as seen from the profile's SSH host, through all of its jump
/// hosts, and waits until its channel to the target is open. The forward's config is written to
/// the runtime folder of `env` ([`SshEnv::run_dir`]). ssh applies ssh_config itself; `cfg` only
/// names the SSH host and its jump hosts in error texts, as the built-in client names them
/// ([`profile::hop_names`]).
pub(crate) async fn start(env: &SshEnv, opts: &SshOptions, cfg: &SshConfig, profile: &SshProfile, host: &str, port: u16) -> Result<SystemStream, SshError> {
    let hops = profile::hop_names(cfg, env, profile);
    let label = &hops[0].label;
    // A failure before ssh could say anything (its config, starting it): the session through
    // the system ssh could not be set up.
    let setup_err = |reason: String| SshError::session(label, reason);
    if matches!(profile.auth, SshAuth::Password { .. }) {
        return Err(SshError::Config {
            profile: profile.name.clone(),
            message: "the system ssh runs without a terminal and cannot ask for a password; \
                      use the built-in client, or a key or the agent"
                .to_owned(),
        });
    }
    let config_err = |message: String| SshError::Config { profile: profile.name.clone(), message };
    check_plain(&profile.host, false).map_err(config_err)?;
    if let Some(u) = &profile.user {
        check_plain(u, true).map_err(config_err)?;
    }
    let jumps = jump_spec(profile).map_err(config_err)?;
    let syntax = syntax_for(env, profile).await;
    let identity = identity_value(profile, syntax).map_err(config_err)?;
    let config = TempConfig::create_in(&env.run_dir, &forward_config(env, profile, syntax).map_err(config_err)?)
        .map_err(|e| setup_err(format!("cannot write the system ssh's config for the forward: {e}")))?;
    // OpenSSH starts the jump hosts' ssh with a command (through the shell, on Unix), with
    // `-F <file>` written into it unquoted and its `%` read as tokens.
    if jumps.is_some() && !command_plain(&config.path.to_string_lossy(), FLAVOR) {
        let reads = match FLAVOR {
            Flavor::Unix => "the shell would read",
            Flavor::Windows => "ssh would take apart in the command for the jump hosts, such as a space",
        };
        return Err(config_err(format!(
            "the system ssh cannot reach jump hosts with its config in {}: the folder name \
             has characters {reads} (set XDG_RUNTIME_DIR to a plain folder)",
            config.path.parent().unwrap_or(&config.path).display()
        )));
    }
    let target = format!("{}:{port}", profile::bracketed(host));
    let mut child = command(env, &config.path, profile, &target, jumps, identity)
        .spawn()
        .map_err(|e| setup_err(format!("cannot run {}: {e}", env.ssh_program.display())))?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        return Err(setup_err(format!("{} started without its standard streams", env.ssh_program.display())));
    };
    let mut said = Said::read(stderr);

    let limit = opts.connect_timeout * 2;
    let start = tokio::select! {
        biased;
        () = said.opened() => Start::Open,
        status = child.wait() => Start::Exited(status),
        () = tokio::time::sleep(limit) => Start::TimedOut,
    };
    match start {
        Start::Open => {
            // Every jump host's ssh has read the config by now: it is not needed any more.
            drop(config);
            Ok(SystemStream { stdin: Some(stdin), stdout, _child: child })
        }
        Start::Exited(status) => {
            let (messages, progress) = said.finished().await;
            Err(ended(&hops, &target, messages, progress, status))
        }
        Start::TimedOut => {
            let m = said.messages();
            let so_far = if m.is_empty() { String::new() } else { format!(": {m}") };
            Err(SshError::session(label, format!("the system ssh did not open the channel to {target} within {} s{so_far}", limit.as_secs())))
        }
    }
}

/// The `ssh -W` to `target` for `profile`, with the forward's config at `config`, the `-J`
/// value `jumps` and the profile's key file `identity` ([`config_value`]). BatchMode, the
/// known_hosts files and the jump hosts' keys are in the config, which the jump hosts' ssh reads
/// too; the log level and the key are on the command line, so that they reach this ssh alone.
/// `-W` implies `-N`, `-T`, ExitOnForwardFailure and ClearAllForwardings.
///
/// The key is an `IdentityFile` option, not `-i`: ssh expands `%` tokens in the path of `-i`
/// too, but takes it only if the path exists as it is given, so a key whose path holds a `%`
/// could not be given there at all (`%d` became the home folder).
fn command(env: &SshEnv, config: &Path, profile: &SshProfile, target: &str, jumps: Option<String>, identity: Option<String>) -> Command {
    // On Windows ssh gets no console window: started from a program that has no console (the
    // app as a window), it would otherwise open one of its own.
    let mut std_cmd = std::process::Command::new(&env.ssh_program);
    kvero_platform::process::hide_console(&mut std_cmd);
    let mut cmd = Command::from(std_cmd);
    cmd.arg("-F").arg(config).args(["-o", LOG_LEVEL]).arg("-W").arg(target);
    if let Some(p) = profile.port {
        cmd.arg("-p").arg(p.to_string());
    }
    if let Some(u) = &profile.user {
        cmd.arg("-l").arg(u);
    }
    if let Some(path) = identity {
        cmd.arg("-o").arg(format!("IdentityFile {path}")).args(["-o", "IdentitiesOnly=yes"]);
    }
    if let Some(spec) = jumps {
        cmd.arg("-J").arg(spec);
    }
    // No agent is an empty SSH_AUTH_SOCK rather than none: every OpenSSH reads either as no
    // agent, but Windows' ssh takes the agent service's pipe when the variable is not set at
    // all.
    cmd.env("SSH_AUTH_SOCK", env.agent_socket.as_deref().map_or(std::ffi::OsStr::new(""), Path::as_os_str));
    cmd.arg("--").arg(&profile.host);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    cmd
}

/// Why an ssh that ended before its channel to `target` opened failed: from what it said
/// ([`failure`]), or, when it said nothing, from how it ended.
fn ended(hops: &[HopName], target: &str, messages: String, progress: Progress, status: io::Result<std::process::ExitStatus>) -> SshError {
    if !messages.is_empty() {
        return failure(hops, target, messages, progress);
    }
    SshError::session(
        &hops[0].label,
        match status {
            Ok(s) => format!("the system ssh ended without a word ({s})"),
            Err(e) => format!("the system ssh could not be waited for: {e}"),
        },
    )
}

/// Refuses a host or user name with anything but the characters names and addresses are made
/// of. OpenSSH before 9.6 turns `-J` into a command run by `sh -c`, and a `ProxyCommand` with
/// `%h` or `%r` puts the names into one too, so a name with shell syntax in it could run
/// commands.
fn check_plain(name: &str, user: bool) -> Result<(), String> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "._-:%".contains(c) || (user && c == '@');
    if !name.is_empty() && !name.starts_with('-') && name.chars().all(allowed) {
        Ok(())
    } else {
        let what = if user { "user name" } else { "host name" };
        Err(format!(
            "the {what} \"{name}\" cannot be given to the system ssh: only letters, digits and \
             . - _ : % are allowed"
        ))
    }
}

/// The `-J` value for the profile's jump hosts, the first hop first (`a,b` reaches `b` through
/// `a`), with IPv6 addresses in brackets. `None` without jump hosts.
fn jump_spec(profile: &SshProfile) -> Result<Option<String>, String> {
    let hops: Vec<&SshProfile> = profile.jumps().collect();
    let mut parts = Vec::new();
    for j in hops.into_iter().rev() {
        let mut spec = String::new();
        if let Some(u) = &j.user {
            check_plain(u, true)?;
            spec.push_str(u);
            spec.push('@');
        }
        check_plain(&j.host, false)?;
        spec.push_str(&profile::bracketed(&j.host));
        if let Some(p) = j.port {
            spec.push_str(&format!(":{p}"));
        }
        parts.push(spec);
    }
    Ok((!parts.is_empty()).then(|| parts.join(",")))
}

#[cfg(test)]
mod tests;
