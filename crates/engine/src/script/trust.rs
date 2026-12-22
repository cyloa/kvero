//! Which scripts before connecting the user let run, and for whom (PLAN-CONNECT-SCRIPT section
//! 7). `connections.toml` is read again when it changes, and it may live in a synced folder: a
//! change that makes Kvero run a program on the next connect must not happen silently. So the
//! user is asked before a script runs for a connection or an SSH profile it has not run for, and
//! again whenever its `run` list changes; "Run" is recorded here. So is the user's word on the
//! Azure CLI that `settings.toml` names, which may come with a synced folder too.
//!
//! One line per answer: `connection` or `ssh`, the connection's id or the profile's name, the
//! script's name, and the SHA-256 of its `run` list, apart by spaces; for the Azure CLI
//! `setting`, the setting's name, `az`, and the hash of the program as a list of one. In a name, spaces, control
//! characters and `%` are written as `%XX`. The hash takes each argument with its length before
//! it, so `["a b"]` and `["a", "b"]` differ. The program's content is not hashed: the user edits
//! their script, and asking after every edit would teach them to click "Run". The record holds
//! no secret; it is private all the same, and written as the trusted host keys' record is:
//! replaced whole, under a lock in this process and one across processes, since `--exec` is
//! another process.
//!
//! A record that is missing or cannot be read trusts nothing, so the user is asked; lines that
//! make no sense are dropped at the next write.

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use kvero_platform::paths;
use sha2::{Digest, Sha256};

/// How many answers the record keeps; the oldest go first. Far more than anyone gives, so it
/// only keeps the file from growing without end.
const KEEP: usize = 2000;

/// A record bigger than this is not read: it is not one this module wrote.
const MAX_BYTES: u64 = 1 << 20;

/// Held by a write of this process, from reading the record to renaming the new one over it.
static WRITING: Mutex<()> = Mutex::new(());

/// Whom a script runs for, as the record keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Whose {
    /// A saved connection, by its id.
    Connection(String),
    /// An SSH profile, by its name.
    Ssh(String),
    /// Where the Azure view set the script for the databases under it (PLAN-AZURE-VIEW
    /// section 7): `azure:<cloud>:<server's host>` or `azure:<cloud>:<subscription>`.
    Scope(String),
    /// A setting of `settings.toml` that names a program, by its section and key: `azure.cli`.
    Setting(String),
}

impl Whose {
    fn kind(&self) -> &'static str {
        match self {
            Whose::Connection(_) => "connection",
            Whose::Ssh(_) => "ssh",
            Whose::Scope(_) => "azure",
            Whose::Setting(_) => "setting",
        }
    }

    fn name(&self) -> &str {
        match self {
            Whose::Connection(n) | Whose::Ssh(n) | Whose::Scope(n) | Whose::Setting(n) => n,
        }
    }
}

/// One answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    whose: Whose,
    script: String,
    digest: String,
}

impl Entry {
    /// A line of the record; `None` for one that is not four fields in the record's form.
    fn parse(line: &str) -> Option<Entry> {
        let mut fields = line.split(' ');
        let kind = fields.next()?;
        let name = unescape(fields.next()?)?;
        let script = unescape(fields.next()?)?;
        let digest = fields.next()?.to_string();
        if fields.next().is_some() || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let whose = match kind {
            "connection" => Whose::Connection(name),
            "ssh" => Whose::Ssh(name),
            "azure" => Whose::Scope(name),
            "setting" => Whose::Setting(name),
            _ => return None,
        };
        Some(Entry { whose, script, digest })
    }

    fn line(&self) -> String {
        format!("{} {} {} {}\n", self.whose.kind(), escape(self.whose.name()), escape(&self.script), self.digest)
    }
}

/// `s` as one field of a line: spaces, control characters and `%` as `%XX`, and an empty name
/// as `%`.
fn escape(s: &str) -> String {
    if s.is_empty() {
        return "%".to_string();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '%' || c.is_whitespace() || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The name a field holds; `None` for one [`escape`] did not write.
fn unescape(field: &str) -> Option<String> {
    if field == "%" {
        return Some(String::new());
    }
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let [b, tail @ ..] = rest {
        if *b == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(*b);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok().filter(|s| !s.is_empty())
}

/// The SHA-256 of a `run` list, in hex: each argument's length in bytes (eight bytes, little
/// endian) before it.
pub(crate) fn digest(run: &[String]) -> String {
    let mut ctx = Sha256::new();
    for arg in run {
        ctx.update((arg.len() as u64).to_le_bytes());
        ctx.update(arg.as_bytes());
    }
    ctx.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The entries of the record at `path`; none when it is missing, too big or cannot be read.
fn load(path: &Path) -> Vec<Entry> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_BYTES => {}
        _ => return Vec::new(),
    }
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    String::from_utf8_lossy(&bytes).lines().filter_map(Entry::parse).collect()
}

/// Whether the user let `script`, with the `run` list of `digest`, run for `whose`.
pub(crate) fn trusted(path: &Path, whose: &Whose, script: &str, digest: &str) -> bool {
    load(path).iter().any(|e| e.whose == *whose && e.script == script && e.digest == digest)
}

/// Records that the user let `script`, with the `run` list of `digest`, run for `whose`, in
/// place of what the record held for that script of `whose` (its `run` list before).
pub(crate) fn note(path: &Path, whose: &Whose, script: &str, digest: &str) -> io::Result<()> {
    // From the read to the rename no other write may run, or the later rename would drop the
    // answer the earlier one noted.
    let _in_process = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let _across = paths::lock_beside(path)?;
    let mut entries = load(path);
    entries.retain(|e| !(e.whose == *whose && e.script == script));
    entries.push(Entry { whose: whose.clone(), script: script.to_string(), digest: digest.to_string() });
    if entries.len() > KEEP {
        entries.drain(..entries.len() - KEEP);
    }
    let text: String = entries.iter().map(Entry::line).collect();
    paths::replace(path, text.as_bytes(), paths::NewFile::Private)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    /// An answer counts for its connection or profile, its script and its `run` list alone: not
    /// for another connection naming the same script, nor for the script once `run` changed,
    /// which takes the old answer's place when it is allowed in turn.
    #[test]
    fn an_answer_counts_for_whom_and_what_it_was_given() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("state").join("trusted-scripts");
        let (acme, shop, jump) = (Whose::Connection("k3f9q2".into()), Whose::Connection("p0b1z8".into()), Whose::Ssh("acme jump".into()));
        let first = digest(&run(&["~/bin/allow-me", "--rule", "kvero"]));
        assert!(!trusted(&record, &acme, "fw", &first), "no record yet");
        note(&record, &acme, "fw", &first).unwrap();
        note(&record, &jump, "fw", &first).unwrap();
        assert!(trusted(&record, &acme, "fw", &first));
        assert!(trusted(&record, &jump, "fw", &first), "a profile's name with a space");
        assert!(!trusted(&record, &shop, "fw", &first), "another connection naming the script");
        assert!(!trusted(&record, &Whose::Ssh("k3f9q2".into()), "fw", &first), "a profile of the connection's id");
        assert!(!trusted(&record, &acme, "other", &first));
        let changed = digest(&run(&["~/bin/allow-me", "--rule", "all"]));
        assert!(!trusted(&record, &acme, "fw", &changed), "run changed");
        note(&record, &acme, "fw", &changed).unwrap();
        assert!(trusted(&record, &acme, "fw", &changed));
        assert!(!trusted(&record, &acme, "fw", &first), "the new run took the old one's place");
        let text = std::fs::read_to_string(&record).unwrap();
        assert_eq!(text, format!("ssh acme%20jump fw {first}\nconnection k3f9q2 fw {changed}\n"));
        // Wine keeps no DACL of a file: it shows one made up from the Unix mode.
        if !kvero_testkit::skip_under_wine("Wine keeps no DACL of a file") {
            assert_ne!(paths::is_private(&record), Some(false), "the file is the user's alone");
        }
    }

    /// The hash sees where one argument ends: the same text split otherwise is another `run`.
    #[test]
    fn the_hash_sees_where_an_argument_ends() {
        assert_ne!(digest(&run(&["a b"])), digest(&run(&["a", "b"])));
        assert_ne!(digest(&run(&["ab", ""])), digest(&run(&["a", "b"])));
        assert_eq!(digest(&run(&["a", "b"])), digest(&run(&["a", "b"])));
        assert_eq!(digest(&[]).len(), 64);
    }

    /// The hash of a `run` list never changes, whichever library computes it: a changed hash
    /// would make every recorded answer stale, and the user be asked about every script again.
    /// The values were computed when the record was first written.
    #[test]
    fn the_hash_of_a_run_list_stays_the_same() {
        assert_eq!(digest(&[]), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(digest(&run(&["a", "b"])), "cf6ab613e3942391f88ed698557e1680f160bd10e88c6b668c50360c10930e2b");
        assert_eq!(digest(&run(&["~/bin/allow-me", "--rule", "kvero"])), "161f21e5ce5be4f973d42711fcfa68334132a819696651d2ff7b7a4c9aed22af");
        assert_eq!(digest(&run(&["ünï", ""])), "cb228dfb333ebed6d3ad6fae11fc0e11a82babfc5c4dbc617243d18ea0487642");
    }

    /// Names with what would split a line, or `%`, read back as they were written.
    #[test]
    fn names_read_back_as_written() {
        for name in ["plain", "with space", "tab\there", "line\nbreak", "50%", "ünïcödé %20", " "] {
            assert_eq!(unescape(&escape(name)).as_deref(), Some(name), "{name:?}");
            assert!(!escape(name).contains([' ', '\n', '\t']), "{name:?}");
        }
        assert_eq!(unescape(&escape("")).as_deref(), Some(""));
        assert_eq!(unescape("%2"), None);
        assert_eq!(unescape("%zz"), None);
    }

    /// A record that is not one (garbage, a folder, too big) trusts nothing and is no error;
    /// the next answer writes a good one, keeping the lines that make sense.
    #[test]
    fn a_corrupt_record_trusts_nothing_and_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-scripts");
        let d = digest(&run(&["x"]));
        let acme = Whose::Connection("k3f9q2".into());
        std::fs::write(&record, format!("\u{FFFD} garbage\nconnection k3f9q2 fw {d} extra\nhost k3f9q2 fw {d}\nconnection k3f9q2 fw short\nssh j fw {d}\n"))
            .unwrap();
        assert!(!trusted(&record, &acme, "fw", &d));
        assert!(trusted(&record, &Whose::Ssh("j".into()), "fw", &d), "a good line among bad ones still counts");
        note(&record, &acme, "fw", &d).unwrap();
        assert_eq!(std::fs::read_to_string(&record).unwrap(), format!("ssh j fw {d}\nconnection k3f9q2 fw {d}\n"));

        std::fs::write(&record, vec![b'1'; (MAX_BYTES + 1) as usize]).unwrap();
        assert!(!trusted(&record, &acme, "fw", &d), "too big: not read");
        let folder = dir.path().join("a-folder");
        std::fs::create_dir(&folder).unwrap();
        assert!(!trusted(&folder, &acme, "fw", &d));
        assert!(note(&folder, &acme, "fw", &d).is_err(), "a folder is not replaced");
    }

    /// The record keeps the newest [`KEEP`] answers; answers given at once, from many threads,
    /// are all kept.
    #[test]
    fn answers_given_at_once_are_all_kept_and_the_oldest_go() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-scripts");
        let d = digest(&run(&["x"]));
        std::thread::scope(|s| {
            for i in 0..16 {
                let (record, d) = (&record, &d);
                s.spawn(move || note(record, &Whose::Connection(format!("c{i}")), "fw", d).unwrap());
            }
        });
        for i in 0..16 {
            assert!(trusted(&record, &Whose::Connection(format!("c{i}")), "fw", &d), "c{i}");
        }
        let lines: String = (0..KEEP).map(|i| format!("connection old{i} fw {d}\n")).collect();
        std::fs::write(&record, lines).unwrap();
        note(&record, &Whose::Connection("new".into()), "fw", &d).unwrap();
        assert!(!trusted(&record, &Whose::Connection("old0".into()), "fw", &d), "the oldest went");
        assert!(trusted(&record, &Whose::Connection("old1".into()), "fw", &d));
        assert!(trusted(&record, &Whose::Connection("new".into()), "fw", &d));
        assert_eq!(load(&record).len(), KEEP);
    }
}
