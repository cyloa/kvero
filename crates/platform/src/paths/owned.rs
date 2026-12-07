//! Files a process makes for itself in a folder that others use too: the temporary file of a
//! write that replaces a file whole ([`super::replace`]), the config the system ssh reads for a
//! forward, the Local scratch database. Each name says which process made it, so whoever makes
//! the next one removes those that a process that is gone left behind (it crashed, or was
//! killed), and leaves those of a process that still runs alone.
//!
//! A name is `<prefix><process>-<n><suffix>`, where `n` numbers this process's files so that two
//! of them differ too: `.connections.toml.4711-0.kvero-tmp`, `ssh-4711-2.conf`,
//! `local-4711-0.sqlite`. A file named after one with something more (SQLite's `-wal` and `-shm`
//! beside a database) belongs to the same process, and goes with it.
//!
//! On Linux the process id alone cannot tell: instances in PID namespaces of their own (Flatpak,
//! a container) can have the same id, often 2, and none sees the processes of the others. There
//! a process holds a lock (`flock`) on each file it made for as long as the file is open, which
//! the system lets go when the process ends, and a file goes only when nobody holds it
//! (`hold`). Elsewhere an id names one running process, and it decides alone.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Numbers this process's files of each suffix, so that two of them never share a name, and the
/// first file of a suffix is always numbered 0: a process that gets the id of one that crashed
/// (a sandbox may hand out the same id each time) then meets the file that one made first, the
/// scratch database above all, and takes it over once nobody holds it. There are a handful of
/// suffixes.
static SEQ: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// The next number of this process's files with `suffix`.
fn next(suffix: &str) -> u64 {
    let mut seq = SEQ.lock().unwrap_or_else(|e| e.into_inner());
    match seq.iter_mut().find(|(s, _)| s == suffix) {
        Some((_, n)) => {
            *n += 1;
            *n - 1
        }
        None => {
            seq.push((suffix.to_owned(), 1));
            0
        }
    }
}

/// Creates a new file in `dir` named `<prefix><process>-<n><suffix>`, after removing the files of
/// that prefix and suffix, and those named after them, that a process that is gone left there.
/// The file is made new, so it is never one another writer has open. This process never gives
/// a name twice, so a file that has its next name already was left by an earlier process that had
/// this one's id: once nobody holds it (on Linux an instance in another PID namespace can have
/// this id and still run), that file goes, with those named after it, and the name is this
/// process's. `private` makes the file the user's alone as it is made (0600; on Windows a DACL
/// of the user alone); otherwise it gets the usual permissions of a new file.
///
/// The file is this process's for as long as the `File` given back (or a clone of it) is open.
/// Once it is written, keep a [`Held`] of it until the file is renamed or removed, or another
/// instance may take it for one left behind.
///
/// `dir` is not made here: the caller makes it, private where its files hold customer data. A
/// `suffix` must not begin with a digit, or the number could not be told from it.
pub fn owned_file(dir: &Path, prefix: &str, suffix: &str, private: bool) -> io::Result<(PathBuf, File)> {
    debug_assert!(!suffix.starts_with(|c: char| c.is_ascii_digit()), "{suffix}");
    remove_stale(dir, prefix, suffix);
    let pid = std::process::id();
    // `None` when another process took the name over before this one held the file.
    let make = |path: &Path| -> io::Result<Option<File>> {
        let file = if private { super::create_private_file(path) } else { OpenOptions::new().write(true).create_new(true).open(path) }?;
        Ok(hold::claim(&file, path).then_some(file))
    };
    for _ in 0..100 {
        let path = dir.join(format!("{prefix}{pid}-{}{suffix}", next(suffix)));
        let made = match make(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !take_over(dir, prefix, suffix, &path) {
                    continue;
                }
                make(&path)
            }
            made => made,
        };
        match made {
            Ok(Some(file)) => return Ok((path, file)),
            // It could not be removed, or another process has the name now: the next name.
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name for the file"))
}

/// Keeps a file [`owned_file`] made marked as this process's until it is dropped. On Linux it
/// keeps the file open, since the file's lock is what tells an instance in another PID namespace
/// that the file is in use. Elsewhere the process id tells that alone, and the file is closed at
/// once, as it always was there: a program that reads it then has it to itself.
pub struct Held {
    #[cfg(target_os = "linux")]
    _file: File,
}

impl Held {
    /// Holds `file`, which [`owned_file`] gave back.
    pub fn new(file: File) -> Held {
        #[cfg(not(target_os = "linux"))]
        drop(file);
        Held {
            #[cfg(target_os = "linux")]
            _file: file,
        }
    }
}

/// Removes the file at `path`, which an earlier process with this one's id left, and those
/// named after it (SQLite's logs beside a database), unless a process holds it. Whether it did.
fn take_over(dir: &Path, prefix: &str, suffix: &str, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let Some(_held) = hold::unheld(path) else { return false };
    for (p, _) in owned_files(dir, prefix, suffix) {
        if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(name)) {
            let _ = fs::remove_file(p);
        }
    }
    true
}

/// The process that made the file called `name`, when [`owned_file`] named it with `prefix` and
/// `suffix`, or it is named after such a file with something more.
fn owner(name: &str, prefix: &str, suffix: &str) -> Option<u32> {
    parse(name, prefix, suffix).map(|(pid, _)| pid)
}

/// [`owner`], and how long the name of the file [`owned_file`] made is: all of `name`, or the
/// part of it that a file named after that one begins with.
fn parse(name: &str, prefix: &str, suffix: &str) -> Option<(u32, usize)> {
    let (pid, rest) = name.strip_prefix(prefix)?.split_once('-')?;
    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
    let digits = !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit());
    if !digits || n == 0 || !rest[n..].starts_with(suffix) {
        return None;
    }
    Some((pid.parse().ok()?, prefix.len() + pid.len() + 1 + n + suffix.len()))
}

/// The files in `dir` that [`owned_file`] made with `prefix` and `suffix`, and those named after
/// them, each with the process that made it. An empty `dir` is the working folder, and the paths
/// are then the bare names, as [`owned_file`] gives them.
pub(super) fn owned_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<(PathBuf, u32)> {
    let read = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Ok(entries) = fs::read_dir(read) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let pid = owner(name.to_str()?, prefix, suffix)?;
            Some((dir.join(name), pid))
        })
        .collect()
}

/// Removes the files of [`owned_files`] whose process is gone. Those of a process that runs,
/// this one's included, are left to it, and so are those a process holds that this one cannot
/// see (in another PID namespace), with the files named after them; one that cannot be removed
/// waits for the next time.
fn remove_stale(dir: &Path, prefix: &str, suffix: &str) {
    let me = std::process::id();
    // Each file with the one it is named after (or is), so that a file goes by that one's holder.
    let mut gone: Vec<(PathBuf, PathBuf)> = owned_files(dir, prefix, suffix)
        .into_iter()
        .filter(|(_, pid)| *pid != me && !crate::process::is_alive(*pid))
        .filter_map(|(path, _)| {
            let name = path.file_name()?.to_str()?;
            let (_, made) = parse(name, prefix, suffix)?;
            Some((path.with_file_name(&name[..made]), path))
        })
        .collect();
    gone.sort();
    for files in gone.chunk_by(|a, b| a.0 == b.0) {
        let Some(_held) = hold::unheld(&files[0].0) else { continue };
        for (_, path) in files {
            let _ = fs::remove_file(path);
        }
    }
}

/// What tells whether a process still uses a file [`owned_file`] made, where its id cannot:
/// Linux, whose PID namespaces give instances the same id. The process that made the file
/// holds an exclusive `flock` on it while the file is open; another takes the same lock on a
/// file of its own before it removes that file, and the maker checks, once it has its lock,
/// that the name is still its file's. So of two processes after one name, one gets it and the
/// other learns that it did not, whatever the order of their steps.
///
/// The lock is only advisory: it keeps nobody from reading the file, the system ssh and SQLite
/// included, and SQLite's own locks (`fcntl`) are apart from it.
#[cfg(target_os = "linux")]
mod hold {
    use std::fs::{self, File, OpenOptions, TryLockError};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    /// Takes the lock of `file`, which this process just made at `path`. False when another
    /// process took the name over in between: it holds the file to remove it, taking it for one
    /// left behind, or it has removed it already. Where the file system has no such locks the
    /// name is this process's, unmarked.
    pub(super) fn claim(file: &File, path: &Path) -> bool {
        match file.try_lock() {
            Ok(()) => is_at(file, path),
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(_)) => true,
        }
    }

    /// When no process holds the file at `path`: the file, locked until it is dropped, so that no
    /// other process takes the name while this one removes it (`None` in it when there is no
    /// file). `None` when a process holds it, or that cannot be told.
    pub(super) fn unheld(path: &Path) -> Option<Option<File>> {
        // Not through a link, and not waiting for a writer, should a FIFO have that name.
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(None),
            Err(_) => return None,
        };
        match file.try_lock() {
            Ok(()) if is_at(&file, path) => Some(Some(file)),
            _ => None,
        }
    }

    /// Whether `path` still names `file`.
    fn is_at(file: &File, path: &Path) -> bool {
        match (file.metadata(), fs::symlink_metadata(path)) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }
}

/// Elsewhere a process id names one running process, so the id decides alone: a file of a
/// process that is gone, or one with this process's id that it never made, is nobody's.
#[cfg(not(target_os = "linux"))]
mod hold {
    use std::fs::File;
    use std::path::Path;

    pub(super) fn claim(_: &File, _: &Path) -> bool {
        true
    }

    pub(super) fn unheld(_: &Path) -> Option<Option<File>> {
        Some(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths;

    /// A name is read back to its process only when it has the prefix, a process id, a number
    /// and the suffix in that order; something after the suffix is a file named after it.
    #[test]
    fn the_process_is_read_back_out_of_the_name() {
        let owner = |name| owner(name, "local-", ".sqlite");
        assert_eq!(owner("local-4711-0.sqlite"), Some(4711));
        assert_eq!(owner("local-4711-12.sqlite-wal"), Some(4711), "SQLite's log beside it");
        assert_eq!(owner("local-4294967295-3.sqlite"), Some(u32::MAX));
        for not in [
            "local-4294967296-0.sqlite", "local-4711.sqlite", "local-4711-.sqlite", "local--0.sqlite", "local-+4711-0.sqlite", "local-47a1-0.sqlite",
            "local-4711-0x.sqlite", "local-4711-0.conf", "local-4711-0.sqlit", "ssh-4711-0.sqlite", "xlocal-4711-0.sqlite",
        ] {
            assert_eq!(owner(not), None, "{not}");
        }
        let temporary = |name| super::owner(name, ".x.sql.", ".kvero-save");
        assert_eq!(temporary(".x.sql.12-3.kvero-save"), Some(12));
        assert_eq!(temporary(".x.sql.12-3.kvero-tmp"), None, "another suffix");
        assert_eq!(temporary(".x.sql.1.12-3.kvero-save"), None, "a temporary file of `x.sql.1`");
    }

    /// A file named as this process's next one that nobody holds was left by an earlier process
    /// that had this one's id (a sandbox may hand out the same id each time): it goes, with those
    /// named after it, and the name is this process's. The first file of a suffix is always numbered 0, so
    /// such a process meets the file its predecessor made first (the scratch database).
    #[test]
    fn a_file_an_earlier_process_with_this_id_left_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        // A suffix of this test alone, so its numbering starts here.
        let left = dir.path().join(format!("left-{pid}-0.only-in-this-test"));
        let log = dir.path().join(format!("left-{pid}-0.only-in-this-test-wal"));
        fs::write(&left, "theirs").unwrap();
        fs::write(&log, "theirs").unwrap();
        let (path, _file) = owned_file(dir.path(), "left-", ".only-in-this-test", true).unwrap();
        assert_eq!(path, left);
        assert_eq!(fs::read(&path).unwrap(), b"", "a new file");
        assert!(!log.exists(), "the log of the one before goes with it");
        let (next, _file) = owned_file(dir.path(), "left-", ".only-in-this-test", true).unwrap();
        assert_eq!(next, dir.path().join(format!("left-{pid}-1.only-in-this-test")));
    }

    /// On Linux an instance in a PID namespace of its own can have this process's id, or one
    /// that looks gone from here, and still run. Its files are held (`flock`), and they stay, with
    /// those named after them, until nobody holds them: two Flatpak windows (both pid 2) saving
    /// one file at once each keep their own temporary file.
    #[cfg(target_os = "linux")]
    #[test]
    fn files_another_running_instance_holds_stay() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let at = |name: String| dir.path().join(name);
        // A suffix of this test alone, so its numbering starts here.
        let suffix = ".held-in-this-test";
        let same_id = [at(format!("held-{pid}-0{suffix}")), at(format!("held-{pid}-0{suffix}-wal"))];
        let looks_gone = [at(format!("held-2000000001-0{suffix}")), at(format!("held-2000000001-0{suffix}-wal"))];
        for f in same_id.iter().chain(&looks_gone) {
            fs::write(f, "theirs").unwrap();
        }
        let hold = |path: &Path| {
            let file = File::open(path).unwrap();
            file.try_lock().unwrap();
            file
        };
        let (same_id_held, looks_gone_held) = (hold(&same_id[0]), hold(&looks_gone[0]));

        let (path, _file) = owned_file(dir.path(), "held-", suffix, true).unwrap();
        assert_eq!(path, at(format!("held-{pid}-1{suffix}")), "the next name");
        for f in same_id.iter().chain(&looks_gone) {
            assert_eq!(fs::read(f).unwrap(), b"theirs", "{}", f.display());
        }

        drop((same_id_held, looks_gone_held));
        assert!(
            eventually(|| {
                owned_file(dir.path(), "held-", suffix, true).unwrap();
                looks_gone.iter().all(|f| !f.exists())
            }),
            "nobody holds them now"
        );
    }

    /// Whether `done` comes true within a few seconds. A program another test starts meanwhile
    /// shares this process's open files until it runs, and with them a lock let go here.
    #[cfg(target_os = "linux")]
    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let start = std::time::Instant::now();
        while !done() {
            if start.elapsed() > std::time::Duration::from_secs(10) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        true
    }

    /// The file `owned_file` gives back is held while it is open, and while a `Held` of it lives;
    /// then it is nobody's.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_file_is_held_while_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = owned_file(dir.path(), "open-", ".held-while-open", true).unwrap();
        assert!(hold::unheld(&path).is_none());
        let held = Held::new(file);
        assert!(hold::unheld(&path).is_none());
        drop(held);
        assert!(eventually(|| hold::unheld(&path).is_some_and(|f| f.is_some())));
        assert!(hold::unheld(&dir.path().join("missing")).is_some_and(|f| f.is_none()), "no file: nobody's");
    }

    /// A process that made a file but has not locked it yet does not get the name when another
    /// took it over meanwhile: that one holds the file to remove it, or has put its own in its
    /// place. And a link is never taken for a file left behind.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_another_process_took_over_is_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x-1-0.conf");

        let made = File::create_new(&path).unwrap();
        let other = hold::unheld(&path).unwrap().unwrap();
        assert!(!hold::claim(&made, &path), "the other one holds it");
        drop(other);

        fs::remove_file(&path).unwrap();
        let theirs = File::create_new(&path).unwrap();
        assert!(!hold::claim(&made, &path), "the name is another file's now");
        assert!(hold::claim(&theirs, &path));

        let link = dir.path().join("x-1-1.conf");
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &link).unwrap();
        fs::write(dir.path().join("elsewhere"), "").unwrap();
        assert!(hold::unheld(&link).is_none());
    }

    /// Files of a process that is gone go, also a read-only one (as a temporary file is that took
    /// the attribute of the read-only file it was to replace; `std::fs::remove_file` removes those
    /// on Windows too, since Rust 1.86) and one named after one; those of a process that runs, of
    /// another prefix or suffix, and other files stay. Two files made at once differ, and are
    /// made private or with the usual permissions as asked.
    #[test]
    fn files_of_a_gone_process_are_swept_and_others_stay() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        // Above any pid Linux hands out (at most 2^22), and not a multiple of 4 as Windows' are.
        let gone = [at("local-2000000001-0.sqlite"), at("local-2000000001-0.sqlite-wal"), at("local-4294967295-7.sqlite-shm")];
        let running = at(&format!("local-{}-999999999.sqlite", std::process::id()));
        let others = [at("local-2000000001-0.conf"), at("ssh-2000000001-0.sqlite"), at("local-notapid-0.sqlite"), at("local.sqlite")];
        for f in gone.iter().chain([&running]).chain(&others) {
            fs::write(f, "theirs").unwrap();
        }
        let mut read_only = fs::metadata(&gone[0]).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&gone[0], read_only).unwrap();

        let (a, _fa) = owned_file(dir.path(), "local-", ".sqlite", true).unwrap();
        let (b, _fb) = owned_file(dir.path(), "local-", ".sqlite", false).unwrap();
        assert_ne!(a, b);
        for f in &gone {
            assert!(!f.exists(), "{}", f.display());
        }
        assert!(running.exists() && others.iter().all(|f| f.exists()));
        let name = a.file_name().unwrap().to_str().unwrap();
        assert_eq!(owner(name, "local-", ".sqlite"), Some(std::process::id()), "{name}");
        if let Some(m) = paths::mode(&a) {
            assert_eq!(m, 0o600);
        }
        assert_eq!(paths::mode(&b), paths::mode(&others[3]), "the usual permissions");
        if !kvero_testkit::skip_under_wine(paths::tests::NO_DACL) {
            assert_eq!(paths::is_private(&a), Some(true));
            assert_eq!(paths::is_private(&b), paths::is_private(&others[3]));
        }
        let mut found = owned_files(dir.path(), "local-", ".sqlite");
        found.sort();
        let mut want = vec![(a, std::process::id()), (b, std::process::id()), (running, std::process::id())];
        want.sort();
        assert_eq!(found, want);
    }
}
