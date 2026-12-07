//! Docker by the project's rules (CLAUDE.md). Our containers are named `kvero-test-…`, publish
//! their ports on 127.0.0.1 with a port Docker picks, and are removed by the test that started
//! them; [`Container::run`] refuses anything else. The other containers and images on this
//! machine belong to other projects: nothing here lists, stops or removes what it did not start.
//!
//! No message of this module shows a password: the rig's own and those a test names with
//! [`hide`] are replaced by `***` in the failed command and in what Docker answered.

use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The start of every container name, so whatever a test leaves behind is recognisable as ours.
pub const PREFIX: &str = "kvero-test-";

/// Counts the rigs of this process, for [`unique_id`].
static SEQ: AtomicUsize = AtomicUsize::new(0);

/// A suffix for the container names of one rig that no other rig takes, of this process or of
/// another: tests run side by side, in several test binaries at once.
pub fn unique_id() -> String {
    format!("{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::SeqCst))
}

/// The passwords a test made up for itself, given to [`hide`].
static HIDDEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps `secret` out of every message of this crate from now on, as the rig's own passwords
/// are: for a password a test makes up and hands to a container.
pub fn hide(secret: &str) {
    let mut hidden = HIDDEN.lock().unwrap_or_else(|p| p.into_inner());
    if !secret.is_empty() && !hidden.iter().any(|s| s == secret) {
        hidden.push(secret.to_owned());
    }
}

/// `text` with the rig's passwords and those given to [`hide`] replaced by `***`.
pub fn redact(text: &str) -> String {
    let hidden = HIDDEN.lock().unwrap_or_else(|p| p.into_inner());
    crate::rig::PASSWORDS.iter().copied().chain(hidden.iter().map(String::as_str)).fold(text.to_owned(), |t, secret| t.replace(secret, "***"))
}

/// Runs `docker <args>` and returns what it printed, trimmed; panics when it fails, with what
/// Docker said on both streams (`sqlcmd` writes its errors to stdout).
pub fn docker(args: &[&str]) -> String {
    let out = docker_output(args);
    assert!(
        out.status.success(),
        "docker {} failed: {}{}",
        redact(&format!("{args:?}")),
        redact(&String::from_utf8_lossy(&out.stderr)),
        redact(&String::from_utf8_lossy(&out.stdout))
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Runs `docker <args>` for a command that may fail, such as a check whose failure is the
/// answer.
pub fn docker_output(args: &[&str]) -> Output {
    Command::new("docker").args(args).output().expect("docker runs")
}

/// Whether `docker <args>` succeeds; its output is dropped.
pub fn docker_ok(args: &[&str]) -> bool {
    Command::new("docker").args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// The loopback port Docker published for `port` of `container`.
pub fn published(container: &str, port: u16) -> u16 {
    let mapped = docker(&["port", container, &format!("{port}/tcp")]);
    mapped
        .lines()
        .find_map(|l| l.strip_prefix("127.0.0.1:"))
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("no port published on 127.0.0.1 in {mapped:?}"))
}

/// A container a test started, removed with its volumes when dropped, also when the test fails.
#[derive(Debug)]
pub struct Container {
    name: String,
}

impl Container {
    /// Starts `docker run -d --name <name> <options> <image> <command>` and returns its guard.
    ///
    /// Panics unless `name` starts with [`PREFIX`] and every port in `options` is published on
    /// 127.0.0.1 with a port Docker picks (`-p 127.0.0.1::<port>`); `-P` and the host's network
    /// are refused, as they would open the container's ports to the whole network. The guard
    /// exists before the container does, so a container Docker creates but cannot start is
    /// removed as well.
    pub fn run(name: impl Into<String>, options: &[&str], image: &str, command: &[&str]) -> Container {
        let name = name.into();
        // Checked before the guard exists: a guard with a name that is not ours would remove
        // another project's container when dropped.
        if let Err(e) = check(&name, options) {
            panic!("{e}");
        }
        let container = Container { name };
        let mut args = vec!["run", "-d", "--name", &container.name];
        args.extend(options);
        args.push(image);
        args.extend(command);
        docker(&args);
        container
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The loopback port Docker published for `port`.
    pub fn published(&self, port: u16) -> u16 {
        published(&self.name, port)
    }

    /// Runs `args` inside the container, as [`docker`] runs a command.
    pub fn exec(&self, args: &[&str]) -> String {
        docker(&[&["exec", &self.name][..], args].concat())
    }

    /// Whether `args` succeed inside the container; their output is dropped.
    pub fn exec_ok(&self, args: &[&str]) -> bool {
        docker_ok(&[&["exec", &self.name][..], args].concat())
    }

    /// The last 40 lines of the container's log, for the message of a server that did not come
    /// up.
    pub fn logs(&self) -> String {
        let out = docker_output(&["logs", "--tail", "40", &self.name]);
        redact(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", "-v", &self.name]).output();
    }
}

/// Whether something listens on TCP `port` in the network namespace of `container`, also when
/// nothing there is published.
pub fn listening(container: &str, port: u16) -> bool {
    let v4 = format!(":{port:04X} 00000000:0000 0A");
    let v6 = format!(":{port:04X} 00000000000000000000000000000000:0000 0A");
    let out = docker_output(&["exec", container, "cat", "/proc/net/tcp", "/proc/net/tcp6"]);
    let table = String::from_utf8_lossy(&out.stdout);
    table.contains(&v4) || table.contains(&v6)
}

/// Waits until something listens on `port` in the network namespace of `container`; `what`
/// names the service for the message when nothing does.
pub fn wait_listening(container: &str, port: u16, what: &str) {
    for _ in 0..300 {
        if listening(container, port) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("{what} did not come up on port {port} in {container}");
}

/// The checks of [`Container::run`] on its name and options; the error says which rule failed.
fn check(name: &str, options: &[&str]) -> Result<(), String> {
    if !name.starts_with(PREFIX) {
        return Err(format!("container {name:?}: the tests' containers are named {PREFIX}…"));
    }
    let mut it = options.iter().copied();
    while let Some(o) = it.next() {
        let publish = match o {
            "-p" | "--publish" => Some(it.next().ok_or_else(|| format!("{name}: {o} needs a value"))?),
            _ => o.strip_prefix("--publish=").or_else(|| o.strip_prefix("-p").filter(|v| !v.is_empty() && !o.starts_with("--"))),
        };
        if let Some(p) = publish.filter(|p| !p.starts_with("127.0.0.1::")) {
            return Err(format!("{name}: ports are published on 127.0.0.1 with a port Docker picks (`127.0.0.1::<port>`), not {p:?}"));
        }
        if matches!(o, "-P" | "--publish-all") {
            return Err(format!("{name}: {o} publishes on every address"));
        }
        let network = match o {
            "--network" | "--net" => it.next(),
            _ => o.strip_prefix("--network=").or_else(|| o.strip_prefix("--net=")),
        };
        if network == Some("host") {
            return Err(format!("{name}: the host's network would open the container's ports to the whole network"));
        }
    }
    Ok(())
}

/// Containers that belong together, removed in the reverse order they were started: one that
/// joined another's network namespace goes before it.
#[derive(Debug, Default)]
pub struct Containers(Vec<Container>);

impl Containers {
    pub fn new() -> Containers {
        Containers(Vec::new())
    }

    /// [`Container::run`], kept with the others.
    pub fn run(&mut self, name: impl Into<String>, options: &[&str], image: &str, command: &[&str]) -> &Container {
        self.0.push(Container::run(name, options, image, command));
        self.0.last().expect("just pushed")
    }
}

impl Drop for Containers {
    fn drop(&mut self) {
        while self.0.pop().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_ports_are_held_to_the_rules() {
        let taken = ["-p", "127.0.0.1::22", "--publish=127.0.0.1::5433", "-p127.0.0.1::3307", "-e", "A=-p", "--network", "container:y"];
        assert_eq!(check("kvero-test-x", &taken), Ok(()));
        assert_eq!(check("kvero-test-x", &["--privileged", "--rm"]), Ok(()));
        for (name, options) in [
            ("other-x", &[][..]),
            ("kvero-test-x", &["-p", "22:22"][..]),
            ("kvero-test-x", &["-p", "127.0.0.1:2222:22"][..]),
            ("kvero-test-x", &["-p0.0.0.0::22"][..]),
            ("kvero-test-x", &["--publish", "::22"][..]),
            ("kvero-test-x", &["-P"][..]),
            ("kvero-test-x", &["--network", "host"][..]),
            ("kvero-test-x", &["--net=host"][..]),
        ] {
            assert!(check(name, options).is_err(), "{name} {options:?} is refused");
        }
    }

    #[test]
    fn passwords_are_left_out_of_messages() {
        hide("made-up-pw");
        let text = redact(&format!("-pmade-up-pw {} {}", crate::rig::PG_PASSWORD, crate::rig::MSSQL_PASSWORD));
        assert_eq!(text, "-p*** *** ***");
    }
}
