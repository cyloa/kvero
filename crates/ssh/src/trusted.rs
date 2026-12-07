//! When Kvero trusted a host key. known_hosts keeps no dates, so the dialog for a changed key
//! could not say when the key on record was added; this is a small record of our own, written
//! when the user trusts and saves a key in the app ([`HostKeyDecision::AcceptAndSave`]), and
//! read when a key changed. A key trusted outside the app (with `ssh`, or by editing
//! known_hosts) is not in it, and the dialog then shows no date.
//!
//! One line per key: the time in seconds since 1970 (UTC), the name known_hosts holds the host
//! under (`host` or `[host]:port`, or ssh_config's `HostKeyAlias`) and the key's `SHA256:`
//! fingerprint, apart by spaces. It holds no secret; host names are the user's business, so the
//! file is private all the same ([`kvero_platform::paths`]).
//!
//! Nothing here may stop a connection: a record that is missing, cannot be read or holds lines
//! that make no sense gives no date (those lines are dropped at the next write), and a record
//! that cannot be written is logged. Each write replaces the file whole through a temporary
//! file of its own, renamed over it, so a reader never sees half of one; and writes take a
//! lock (in this process and, through a lock file beside the record, across processes), so two
//! keys saved at once are both kept.
//!
//! [`HostKeyDecision::AcceptAndSave`]: crate::HostKeyDecision::AcceptAndSave

use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use kvero_platform::paths;

/// How many keys the record keeps; the oldest go first. Far more than anyone trusts, so it
/// only keeps the file from growing without end.
const KEEP: usize = 2000;

/// A record bigger than this is not read: it is not one this module wrote.
const MAX_BYTES: u64 = 1 << 20;

/// Held by a write of this process, from reading the record to renaming the new one over it.
static WRITING: Mutex<()> = Mutex::new(());

/// One trusted key.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    at: u64,
    name: String,
    fingerprint: String,
}

impl Entry {
    /// A line of the record; `None` for one that is not three fields in the record's form.
    fn parse(line: &str) -> Option<Entry> {
        let mut fields = line.split_ascii_whitespace();
        let at = fields.next()?.parse().ok()?;
        let name = fields.next()?.to_owned();
        let fingerprint = fields.next()?.to_owned();
        if fields.next().is_some() || !fingerprint.starts_with("SHA256:") {
            return None;
        }
        Some(Entry { at, name, fingerprint })
    }
}

/// Whether `s` can stand as a field of a line: a host name or fingerprint with a space or a
/// line break in it would read back as something else.
fn field(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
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

/// When the key `fingerprint` of the host known_hosts names `name` was trusted in the app, in
/// seconds since 1970; `None` when the record does not say.
pub(crate) fn added(path: &Path, name: &str, fingerprint: &str) -> Option<u64> {
    load(path).into_iter().filter(|e| e.name == name && e.fingerprint == fingerprint).map(|e| e.at).max()
}

/// Notes that the key `fingerprint` of `name` was trusted at `at` (seconds since 1970), in
/// place of an earlier note of the same key.
pub(crate) fn note(path: &Path, name: &str, fingerprint: &str, at: u64) -> io::Result<()> {
    if !field(name) || !field(fingerprint) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a host name or fingerprint with a space in it"));
    }
    // From the read to the rename no other write may run, or the later rename would drop the
    // key the earlier one noted.
    let _in_process = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let _across = paths::lock_beside(path)?;
    let mut entries = load(path);
    entries.retain(|e| !(e.name == name && e.fingerprint == fingerprint));
    entries.push(Entry { at, name: name.to_owned(), fingerprint: fingerprint.to_owned() });
    if entries.len() > KEEP {
        // The oldest go; among equal times, those noted first.
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| (entries[i].at, i));
        let drop: std::collections::HashSet<usize> = order[..entries.len() - KEEP].iter().copied().collect();
        entries = entries.into_iter().enumerate().filter(|(i, _)| !drop.contains(i)).map(|(_, e)| e).collect();
    }
    let mut text = String::new();
    for e in &entries {
        text.push_str(&format!("{} {} {}\n", e.at, e.name, e.fingerprint));
    }
    paths::replace(path, text.as_bytes(), paths::NewFile::Private)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM";
    const B: &str = "SHA256:Zm9vYmFyYmF6cXV4cXV1eHF1dXhxdXV4cXV1eHF1dXg";

    /// A key noted is found by its host and fingerprint, not by another key of the host or the
    /// same key of another host; noting it again moves its time.
    #[test]
    fn a_noted_key_is_found_by_host_and_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("state").join("trusted-host-keys");
        assert_eq!(added(&record, "db", A), None, "no record yet");
        note(&record, "db", A, 1_000).unwrap();
        note(&record, "[jump]:2222", B, 2_000).unwrap();
        assert_eq!(added(&record, "db", A), Some(1_000));
        assert_eq!(added(&record, "[jump]:2222", B), Some(2_000));
        assert_eq!(added(&record, "db", B), None, "another key of the host");
        assert_eq!(added(&record, "jump", B), None, "the key under another name");
        note(&record, "db", A, 3_000).unwrap();
        assert_eq!(added(&record, "db", A), Some(3_000));
        let text = std::fs::read_to_string(&record).unwrap();
        assert_eq!(text, format!("2000 [jump]:2222 {B}\n3000 db {A}\n"), "one line a key, no other");
        assert_ne!(paths::is_private(&record), Some(false), "the file is the user's alone");
        assert_ne!(paths::is_private(&dir.path().join("state")), Some(false), "and so is its folder");
        let left: Vec<_> = std::fs::read_dir(dir.path().join("state")).unwrap().flatten().map(|e| e.file_name()).collect();
        let mut left: Vec<_> = left.iter().map(|n| n.to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [".trusted-host-keys.lock", "trusted-host-keys"], "no temporary file left");
    }

    /// A record that is a symbolic link (dotfiles kept with stow) stays one: the file it points
    /// to is written, as for `connections.toml` and the session.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn a_record_that_is_a_link_stays_one() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles").join("trusted-host-keys");
        std::fs::create_dir(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "9 ok SHA256:y\n").unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let record = state.join("trusted-host-keys");
        std::fs::soft_link("../dotfiles/trusted-host-keys", &record).unwrap();
        note(&record, "db", A, 10).unwrap();
        assert!(std::fs::symlink_metadata(&record).unwrap().file_type().is_symlink(), "the link was replaced by a file");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), format!("9 ok SHA256:y\n10 db {A}\n"));
        assert_eq!(added(&record, "db", A), Some(10));
    }

    /// A record that is not one (garbage, binary, a folder, too big) gives no date and is no
    /// error; the next note writes a good one, keeping the lines that make sense.
    #[test]
    fn a_corrupt_record_gives_no_date_and_is_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-host-keys");
        std::fs::write(&record, b"\xff\xfe garbage\n12 db\nnot-a-time db SHA256:x\n5 db MD5:aa\n7 db SHA256:x extra\n9 ok SHA256:y\n").unwrap();
        assert_eq!(added(&record, "db", "SHA256:x"), None);
        assert_eq!(added(&record, "ok", "SHA256:y"), Some(9), "a good line among bad ones still counts");
        note(&record, "db", A, 10).unwrap();
        assert_eq!(std::fs::read_to_string(&record).unwrap(), format!("9 ok SHA256:y\n10 db {A}\n"));

        std::fs::write(&record, vec![b'1'; (MAX_BYTES + 1) as usize]).unwrap();
        assert_eq!(added(&record, "db", A), None, "too big: not read");
        note(&record, "db", A, 11).unwrap();
        assert_eq!(added(&record, "db", A), Some(11));

        let folder = dir.path().join("a-folder");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(added(&folder, "db", A), None);
        assert!(note(&folder, "db", A, 1).is_err(), "a folder is not replaced");
        assert!(folder.is_dir());
    }

    /// A name or fingerprint that would not read back as one field is not noted.
    #[test]
    fn a_field_with_a_space_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-host-keys");
        assert!(note(&record, "db host", A, 1).is_err());
        assert!(note(&record, "db", "SHA256:a\nb", 1).is_err());
        assert!(!record.exists());
    }

    /// The record keeps the newest [`KEEP`] keys.
    #[test]
    fn the_oldest_keys_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-host-keys");
        let lines: String = (0..KEEP as u64).map(|i| format!("{} h{i} {A}\n", 100 + i)).collect();
        std::fs::write(&record, lines).unwrap();
        note(&record, "new", A, 5).unwrap();
        assert_eq!(added(&record, "new", A), None, "older than every other: it goes at once");
        note(&record, "newer", A, 10_000).unwrap();
        assert_eq!(added(&record, "newer", A), Some(10_000));
        assert_eq!(added(&record, "h0", A), None, "the oldest went");
        assert_eq!(added(&record, "h1", A), Some(101));
        assert_eq!(load(&record).len(), KEEP);
    }

    /// Keys noted at once, from many threads, are all kept: no write drops another's.
    #[test]
    fn keys_noted_at_once_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("trusted-host-keys");
        std::thread::scope(|s| {
            for i in 0..16 {
                let record = &record;
                s.spawn(move || note(record, &format!("host{i}"), A, i).unwrap());
            }
        });
        for i in 0..16 {
            assert_eq!(added(&record, &format!("host{i}"), A), Some(i), "host{i}");
        }
    }
}
