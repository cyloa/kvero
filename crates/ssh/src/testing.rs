//! Helpers for tests of code that logs in through this crate, behind the `testing` feature so the
//! app never carries them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use russh::keys::PublicKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::{Cipher, Kdf, LineEnding};

use crate::Secret;
use crate::prompt::{HostKeyDecision, KeyboardInteractive, LoginTarget, PromptFuture, Prompter, UnknownHostKey};

/// A [`Prompter`] with fixed answers that records what it was asked, never what it answered.
/// Without an answer set for a question, it cancels that question, as a user who closes the
/// dialog would.
pub struct ScriptedPrompter {
    host_key: HostKeyDecision,
    password: Option<&'static str>,
    passphrase: Option<&'static str>,
    keyboard: Option<&'static str>,
    asked: Mutex<Vec<String>>,
}

impl ScriptedPrompter {
    /// Answers an unknown host key with `host_key`, and cancels every other question.
    pub fn new(host_key: HostKeyDecision) -> ScriptedPrompter {
        ScriptedPrompter { host_key, password: None, passphrase: None, keyboard: None, asked: Mutex::new(Vec::new()) }
    }

    /// Answers password questions with `password`.
    pub fn with_password(mut self, password: &'static str) -> ScriptedPrompter {
        self.password = Some(password);
        self
    }

    /// Answers passphrase questions with `passphrase`.
    pub fn with_passphrase(mut self, passphrase: &'static str) -> ScriptedPrompter {
        self.passphrase = Some(passphrase);
        self
    }

    /// Answers every prompt of a keyboard-interactive round with `answer`.
    pub fn with_keyboard(mut self, answer: &'static str) -> ScriptedPrompter {
        self.keyboard = Some(answer);
        self
    }

    /// The questions so far, in order: `host key <host>:<port> <key type> <fingerprint>`,
    /// `password <user>@<host>:<port>`, `passphrase <key file>` and `kbd <prompts>`.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn note(&self, question: String) {
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).push(question);
    }
}

impl Prompter for ScriptedPrompter {
    fn unknown_host_key<'a>(&'a self, key: &'a UnknownHostKey) -> PromptFuture<'a, HostKeyDecision> {
        self.note(format!("host key {}:{} {} {}", key.host, key.port, key.key_type, key.fingerprint));
        Box::pin(async move { self.host_key })
    }

    fn password<'a>(&'a self, target: &'a LoginTarget, _own: bool) -> PromptFuture<'a, Option<Secret>> {
        self.note(format!("password {}@{}:{}", target.user, target.host, target.port));
        Box::pin(async move { self.password.map(Secret::from) })
    }

    fn key_passphrase<'a>(&'a self, _target: &'a LoginTarget, key_file: &'a Path, _own: bool) -> PromptFuture<'a, Option<Secret>> {
        self.note(format!("passphrase {}", key_file.display()));
        Box::pin(async move { self.passphrase.map(Secret::from) })
    }

    fn keyboard_interactive<'a>(&'a self, round: &'a KeyboardInteractive) -> PromptFuture<'a, Option<Vec<Secret>>> {
        self.note(format!("kbd {:?}", round.prompts));
        let n = round.prompts.len();
        Box::pin(async move { self.keyboard.map(|a| vec![Secret::from(a); n]) })
    }
}

/// One thing a stand-in program ([`fake_program`]) does, in the order given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Writes these bytes and a line break to stderr. They need not be UTF-8.
    Say(Vec<u8>),
    /// [`Step::Say`] this line so many times.
    SayTimes(String, usize),
    /// Writes its arguments, one per line, into this file, which appears whole at once.
    WriteArgs(PathBuf),
    /// Reads stdin to its end, then writes how many bytes came to stdout, as `wc -c` does.
    CountInput,
    /// Copies stdin to stdout until stdin ends, as `cat` does.
    CopyInput,
    /// Waits this long.
    Sleep(Duration),
    /// Ends with this exit code.
    Exit(u8),
}

/// [`Step::Say`] of a line of text.
pub fn say(line: &str) -> Step {
    Step::Say(line.as_bytes().to_vec())
}

/// Writes a stand-in for a program such as `ssh` into `dir`, which a test names in
/// [`crate::SshEnv::ssh_program`], and returns its path: a program that takes whatever
/// arguments it is given and does `steps`, then ends with 0 unless a step ended it before.
///
/// On Unix it is a POSIX shell script. On Windows, which runs no such script, it is a copy of
/// the `kvero-ssh-stand-in` program (this crate's, built with the `testing` feature for its
/// tests) as `<name>.exe`, which reads its steps from `<name>.steps` beside itself.
///
/// Asked for its version (`-V`, as the system ssh backend asks), it says a current OpenSSH's
/// instead and ends; [`fake_program_with_version`] names another.
pub fn fake_program(dir: &Path, name: &str, steps: &[Step]) -> PathBuf {
    fake_program_with_version(dir, name, STAND_IN_VERSION, steps)
}

/// What a [`fake_program`] says to `-V`.
pub const STAND_IN_VERSION: &str = "OpenSSH_10.2p1 (Kvero stand-in)";

/// [`fake_program`], saying `version` to `-V`, as `ssh -V` says its version on stderr.
pub fn fake_program_with_version(dir: &Path, name: &str, version: &str, steps: &[Step]) -> PathBuf {
    #[cfg(unix)]
    {
        let path = dir.join(name);
        let escaped: String = version.bytes().map(|b| format!("\\0{b:03o}")).collect();
        let version = format!("if [ \"$1\" = -V ]; then printf '%b\\n' '{escaped}' >&2; exit 0; fi\n");
        std::fs::write(&path, format!("#!/bin/sh\n{version}{}", shell_script(steps))).expect("the fake program is written");
        let made = std::process::Command::new("chmod").arg("700").arg(&path).status();
        assert!(made.is_ok_and(|s| s.success()), "chmod {}", path.display());
        path
    }
    #[cfg(not(unix))]
    {
        let path = dir.join(name).with_extension(std::env::consts::EXE_EXTENSION);
        std::fs::copy(stand_in_program(), &path).expect("the stand-in program is copied");
        std::fs::write(path.with_extension("steps"), step_lines(steps)).expect("the stand-in's steps are written");
        std::fs::write(path.with_extension("version"), version).expect("the stand-in's version is written");
        path
    }
}

/// The `kvero-ssh-stand-in` program, which Cargo builds into the profile's folder
/// (`target/debug`) when it builds this crate's integration tests. The test programs sit below
/// that folder: one level down in `deps` in Cargo's old layout, deeper in the build-dir layout
/// (`build/kvero-ssh/<hash>/out`), so the nearest folder above that holds it is the one.
#[cfg(not(unix))]
fn stand_in_program() -> PathBuf {
    let exe = std::env::current_exe().expect("the test program's path");
    let name = format!("kvero-ssh-stand-in{}", std::env::consts::EXE_SUFFIX);
    let found = exe.ancestors().skip(1).map(|d| d.join(&name)).find(|p| p.is_file());
    found.unwrap_or_else(|| panic!("{name} is not built next to {}: run the tests of kvero-ssh without --lib, so Cargo builds it", exe.display()))
}

/// `steps` as POSIX shell. A last [`Step::Sleep`] is the script's `exec`, so that the program
/// stopped is the one sleeping and nothing is left behind.
#[cfg(unix)]
fn shell_script(steps: &[Step]) -> String {
    // Every byte but letters and digits as an octal escape, which printf's `%b` writes as the
    // byte: so any bytes reach stderr as they are, quotes and `%` included.
    let escaped =
        |bytes: &[u8]| -> String { bytes.iter().map(|&b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("\\0{b:03o}") }).collect() };
    let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    let mut out = String::new();
    for (n, step) in steps.iter().enumerate() {
        let line = match step {
            Step::Say(bytes) => format!("printf '%b\\n' '{}' >&2", escaped(bytes)),
            Step::SayTimes(line, times) => {
                format!("i=0; while [ $i -lt {times} ]; do printf '%b\\n' '{}' >&2; i=$((i+1)); done", escaped(line.as_bytes()))
            }
            Step::WriteArgs(file) => {
                let tmp = quote(&file.with_extension("tmp"));
                format!("printf '%s\\n' \"$@\" > {tmp} && mv {tmp} {}", quote(file))
            }
            Step::CountInput => "wc -c".to_owned(),
            Step::CopyInput => "cat".to_owned(),
            Step::Sleep(d) if n + 1 == steps.len() => format!("exec sleep {}", d.as_secs_f64()),
            Step::Sleep(d) => format!("sleep {}", d.as_secs_f64()),
            Step::Exit(code) => format!("exit {code}"),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// `steps` as the stand-in program reads them, one a line, with their bytes in hex.
#[cfg_attr(unix, allow(dead_code))]
fn step_lines(steps: &[Step]) -> String {
    let hex = |b: &[u8]| -> String { b.iter().map(|b| format!("{b:02x}")).collect() };
    let mut out = String::new();
    for step in steps {
        let line = match step {
            Step::Say(bytes) => format!("say {}", hex(bytes)),
            Step::SayTimes(line, times) => format!("say-times {times} {}", hex(line.as_bytes())),
            Step::WriteArgs(file) => format!("write-args {}", hex(file.to_str().expect("a test's path is UTF-8").as_bytes())),
            Step::CountInput => "count-input".to_owned(),
            Step::CopyInput => "copy-input".to_owned(),
            Step::Sleep(d) => format!("sleep {}", d.as_millis()),
            Step::Exit(code) => format!("exit {code}"),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// The steps of [`step_lines`], read back; `None` for a line that is none of them.
fn parse_steps(text: &str) -> Option<Vec<Step>> {
    let unhex = |s: &str| -> Option<Vec<u8>> {
        s.len().is_multiple_of(2).then_some(())?;
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
    };
    text.lines()
        .map(|line| {
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            Some(match word {
                "say" => Step::Say(unhex(rest)?),
                "say-times" => {
                    let (times, line) = rest.split_once(' ')?;
                    Step::SayTimes(String::from_utf8(unhex(line)?).ok()?, times.parse().ok()?)
                }
                "write-args" => Step::WriteArgs(PathBuf::from(String::from_utf8(unhex(rest)?).ok()?)),
                "count-input" => Step::CountInput,
                "copy-input" => Step::CopyInput,
                "sleep" => Step::Sleep(Duration::from_millis(rest.parse().ok()?)),
                "exit" => Step::Exit(rest.parse().ok()?),
                _ => return None,
            })
        })
        .collect()
}

/// The `kvero-ssh-stand-in` program: does the steps in the `.steps` file beside itself
/// ([`fake_program`]), and ends; asked for `-V`, it says the `.version` file's text instead.
pub fn run_stand_in() -> ! {
    use std::io::{Read, Write};
    let exe = std::env::current_exe().expect("the stand-in's own path");
    if std::env::args().nth(1).as_deref() == Some("-V") {
        let version = std::fs::read_to_string(exe.with_extension("version")).unwrap_or_default();
        eprintln!("{version}");
        std::process::exit(0);
    }
    let text = std::fs::read_to_string(exe.with_extension("steps")).expect("the stand-in's steps");
    let steps = parse_steps(&text).expect("the stand-in's steps are well formed");
    let (mut stdin, mut stdout, mut stderr) = (std::io::stdin().lock(), std::io::stdout().lock(), std::io::stderr().lock());
    for step in steps {
        match step {
            Step::Say(bytes) => {
                let _ = stderr.write_all(&bytes).and_then(|()| stderr.write_all(b"\n"));
            }
            Step::SayTimes(line, times) => {
                for _ in 0..times {
                    let _ = writeln!(stderr, "{line}");
                }
            }
            Step::WriteArgs(file) => {
                let args: String = std::env::args().skip(1).map(|a| a + "\n").collect();
                let tmp = file.with_extension("tmp");
                std::fs::write(&tmp, args).expect("the arguments are written");
                std::fs::rename(&tmp, &file).expect("the arguments are moved into place");
            }
            Step::CountInput => {
                let mut all = Vec::new();
                let _ = stdin.read_to_end(&mut all);
                let _ = writeln!(stdout, "{}", all.len()).and_then(|()| stdout.flush());
            }
            Step::CopyInput => {
                let mut buf = [0u8; 8192];
                while let Ok(n @ 1..) = stdin.read(&mut buf) {
                    if stdout.write_all(&buf[..n]).and_then(|()| stdout.flush()).is_err() {
                        break;
                    }
                }
            }
            Step::Sleep(d) => std::thread::sleep(d),
            Step::Exit(code) => std::process::exit(code.into()),
        }
    }
    std::process::exit(0)
}

/// A throwaway Ed25519 key, the same for the same `seed`, written to `path` unencrypted, in
/// OpenSSH's format; its public half, for a server to take.
pub fn write_key(path: &Path, seed: u8) -> PublicKey {
    let key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("the key's folder is made");
    }
    let text = key.to_openssh(LineEnding::LF).expect("the key is written as text");
    std::fs::write(path, text.as_bytes()).expect("the key is written");
    key.public_key().clone()
}

/// [`write_key`], encrypted with `passphrase` (with a single bcrypt round, so tests stay fast).
pub fn write_encrypted_key(path: &Path, seed: u8, passphrase: &str) -> PublicKey {
    let key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    let kdf = Kdf::Bcrypt { salt: vec![1; 16], rounds: 1 };
    let enc = key.encrypt_with(Cipher::Aes256Ctr, kdf, 0x5eed_5eed, passphrase).expect("the key is encrypted");
    let text = enc.to_openssh(LineEnding::LF).expect("the key is written as text");
    std::fs::write(path, text.as_bytes()).expect("the key is written");
    key.public_key().clone()
}
