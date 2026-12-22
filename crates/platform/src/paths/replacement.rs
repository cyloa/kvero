//! Replacing a file whole: `connections.toml`, the session, the records of trusted host keys
//! and scripts, the user's `.sql` files and charts, exports. Each write makes a temporary file of
//! its own beside the target ([`super::owned_file`], named
//! `.<name>.<process>-<n><suffix>`), made new so it is never a file another writer has open,
//! and renames it over the target once it is complete: two windows writing one file at once
//! never write into the same temporary file, and the write that completes last is the file. The
//! next write removes those left by a process that is gone (a crash).
//!
//! [`replace`] is how all of them but exports are written, so all of them treat a symbolic link
//! and the old file's permissions alike. It writes through a [`Replacement`], which an export,
//! writing its file a piece at a time, uses as well.
//!
//! What differs between systems is what "private" and "the old file's permissions" are (mode
//! bits, or on Windows a DACL), and the rename itself, which on Windows has to be asked to replace
//! a file that is open or read-only as Unix does ([`super::replace_file`]).

use std::fs::{File, Metadata};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::Permissions;

/// Who may read the file a [`replace`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewFile {
    /// The user alone (0600; on Windows a DACL of the user alone), whatever the file it replaces
    /// allowed: customer data (the session), `connections.toml` and the trust records.
    Private,
    /// Whoever could read the file it replaces, whose permissions it keeps; a file that was not
    /// there gets the usual ones. The user's own files (a saved `.sql` file, a chart).
    LikeExisting,
}

impl NewFile {
    /// The suffix of the temporary files of a [`replace`] of this kind. These are the names
    /// `connections.toml`, the session and the user's files have always been written with, so
    /// what an earlier version left of those is still found. The two trust records had `.tmp`
    /// files for a day before they came here (unreleased); those are not looked for.
    pub fn suffix(self) -> &'static str {
        match self {
            NewFile::Private => ".kvero-tmp",
            NewFile::LikeExisting => ".kvero-save",
        }
    }
}

/// Replaces the file at `path` with `bytes`: written to a temporary file of this write's own, on
/// disk, given its permissions (see [`NewFile`]), then renamed over the old file. On failure the
/// temporary file is removed and the old file is as it was.
///
/// A `path` that is a symbolic link (dotfiles kept with stow) is written where it points,
/// through any chain of links, so the link stays a link; a link whose file is missing still
/// names where the file goes. A link that another user may have planted is an error
/// ([`link_target`]). The temporary file is made next to that file, so the rename stays within one
/// file system.
///
/// The temporary file is private until it is complete and has its permissions: made with the
/// usual mode, it could be more open than the file it replaces (a `0600` file saved under umask
/// 022), and someone who opened it meanwhile could still read what was written.
///
/// The folder is not made here; a caller whose folder holds customer data makes it private.
pub fn replace(path: &Path, bytes: &[u8], new: NewFile) -> io::Result<()> {
    // The permissions are those of the file at the end of the links, and whether there are any
    // decides how the temporary file is made.
    let target = link_target(path)?;
    let permissions = match new {
        NewFile::Private => None,
        NewFile::LikeExisting => super::permissions(&target),
    };
    let mut file = Replacement::create(&target, new.suffix(), new == NewFile::Private || permissions.is_some())?;
    file.write_all(bytes)?;
    file.commit_with(permissions.as_ref())
}

/// A file that takes the place of the file at a path only once it is complete: written a piece
/// at a time to a temporary file of its own beside that file, then put on disk, closed and
/// renamed over it ([`Replacement::commit`]). Dropped before that (a cancel, an error, a
/// shutdown), the temporary file is removed and the old file stays as it was. [`replace`] writes
/// its files through one, and so does an export.
///
/// A path that is a symbolic link stays a link: the file at the end of the links is replaced
/// ([`link_target`]), and the temporary file sits beside that file, so the rename stays within
/// one file system.
#[derive(Debug)]
pub struct Replacement {
    /// The file it replaces: the path, or the file at the end of its links.
    target: PathBuf,
    part: PathBuf,
    /// `None` once the file is closed.
    out: Option<BufWriter<File>>,
    /// It took the target's place.
    committed: bool,
}

impl Replacement {
    /// Creates the temporary file with `suffix` for `path`, beside the file it replaces; those
    /// left there by a process that is gone (a crash) are removed first. `private` makes it the
    /// user's alone; otherwise it gets the usual permissions of a new file. Links that lead round
    /// in a circle, or that another user may have planted, are an error ([`link_target`]).
    pub fn create(path: &Path, suffix: &str, private: bool) -> io::Result<Replacement> {
        let target = link_target(path)?;
        let (part, out) = super::owned_file(folder(&target), &prefix(&target), suffix, private)?;
        Ok(Replacement { target, part, out: Some(BufWriter::with_capacity(256 * 1024, out)), committed: false })
    }

    /// The temporary file the bytes go to until it is complete.
    pub fn part(&self) -> &Path {
        &self.part
    }

    /// Puts the complete file in the old one's place: written out, on disk, renamed over it (or
    /// the file its links end at), with the temporary file's own permissions. Its name stays held
    /// until the rename has taken it ([`super::Held`]). On failure it is removed, and the old file
    /// is as it was.
    ///
    /// It is on disk before the rename: after a crash the file is the old one or the new one,
    /// never a new one that is empty or cut.
    pub fn commit(self) -> io::Result<()> {
        self.commit_with(None)
    }

    /// [`Replacement::commit`], giving the file `permissions` first, once it is on disk.
    fn commit_with(mut self, permissions: Option<&Permissions>) -> io::Result<()> {
        let out = self.out.take().ok_or_else(closed)?;
        let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        file.sync_all()?;
        if let Some(p) = permissions {
            super::set_permissions(&file, &self.part, p)?;
        }
        let _held = super::Held::new(file);
        super::replace_file(&self.part, &self.target)?;
        self.committed = true;
        Ok(())
    }

    fn out(&mut self) -> io::Result<&mut BufWriter<File>> {
        self.out.as_mut().ok_or_else(closed)
    }
}

fn closed() -> io::Error {
    io::Error::other("the temporary file is closed")
}

impl Write for Replacement {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out()?.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out()?.flush()
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        // Without writing out what is buffered, the file goes; held until it has ([`super::Held`]).
        let _held = self.out.take().map(|out| super::Held::new(out.into_parts().0));
        let _ = std::fs::remove_file(&self.part);
    }
}

/// Where a write of `path` goes: `path` itself, or the file a symbolic link there points to,
/// through any chain of links. A link whose target is missing still names where the file goes.
/// The temporary file of the write goes beside what this gives, so its rename stays within one
/// file system and replaces the file, not the link.
///
/// A link that another user made in a folder others can write to (`/tmp`) is an error: it could
/// lead a file saved there under a known name over any file of the user's. The system refuses to
/// open a file through such a link (Linux's `fs.protected_symlinks`), but the links are read here,
/// where it does not look.
pub fn link_target(path: &Path) -> io::Result<PathBuf> {
    end_of_links(path, super::sys::is_planted)
}

/// [`link_target`], with `is_planted` to say of a link, by its folder and its own metadata,
/// whether another user may have planted it.
fn end_of_links(path: &Path, is_planted: impl Fn(&Path, &Metadata) -> io::Result<bool>) -> io::Result<PathBuf> {
    let mut at = path.to_path_buf();
    // As many links as the system follows before it calls it a loop.
    for _ in 0..40 {
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => {
                let to = std::fs::read_link(&at)?;
                let dir = Some(folder(&at)).filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
                if is_planted(dir, &m)? {
                    let why = format!(
                        "{} is a link to {} that another user made in a folder others can write to, so nothing is saved through it. \
                         Choose another name or folder, or remove the link",
                        at.display(),
                        to.display()
                    );
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
                }
                at = match at.parent() {
                    Some(dir) if to.is_relative() => dir.join(to),
                    _ => to,
                };
            }
            _ => return Ok(at),
        }
    }
    Err(io::Error::other(format!("{}: too many levels of symbolic links", path.display())))
}

/// The temporary files with `suffix` of writes to `path` that are under way or were left over,
/// beside `path` itself (not where its links lead: [`link_target`] says where that is).
pub fn temporary_files(path: &Path, suffix: &str) -> Vec<PathBuf> {
    super::owned::owned_files(folder(path), &prefix(path), suffix).into_iter().map(|(p, _)| p).collect()
}

/// The folder of `path`, where its temporary files go; empty for a bare name, which is in the
/// working folder.
fn folder(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

/// How the names of the temporary files for `path` begin: `.<name>.`.
fn prefix(path: &Path) -> String {
    let name = path.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    format!(".{name}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{self, lock_beside};
    use std::fs;

    const NO_DACL: &str = paths::tests::NO_DACL;

    /// A record is replaced whole, private, and leaves no temporary file; one a process that
    /// is gone left is removed at the next write, one of a process that runs is left alone.
    #[test]
    fn a_record_is_replaced_whole_and_temporary_files_of_a_gone_process_go() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("state").join("trusted-things");
        let _lock = lock_beside(&record).unwrap();
        replace(&record, b"one\n", NewFile::Private).unwrap();
        replace(&record, b"two\n", NewFile::Private).unwrap();
        assert_eq!(fs::read_to_string(&record).unwrap(), "two\n");
        if !kvero_testkit::skip_under_wine(NO_DACL) {
            assert_ne!(paths::is_private(&record), Some(false), "the file is the user's alone");
            assert_ne!(paths::is_private(&dir.path().join("state")), Some(false), "and so is its folder");
        }
        let mut left: Vec<_> = fs::read_dir(dir.path().join("state")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [".trusted-things.lock", "trusted-things"], "no temporary file left");

        // Above any pid Linux hands out (at most 2^22), and not a multiple of 4 as Windows'.
        let stale = dir.path().join("state").join(".trusted-things.2000000001-3.kvero-tmp");
        fs::write(&stale, "half").unwrap();
        let ours = dir.path().join("state").join(format!(".trusted-things.{}-{}.kvero-tmp", std::process::id(), u64::MAX));
        fs::write(&ours, "busy").unwrap();
        replace(&record, b"three\n", NewFile::Private).unwrap();
        assert!(!stale.exists());
        assert!(ours.exists());

        let folder = dir.path().join("a-folder");
        fs::create_dir(&folder).unwrap();
        assert!(replace(&folder, b"x", NewFile::Private).is_err(), "a folder is not replaced");
        assert!(folder.is_dir());
    }

    /// A private record that is a symbolic link (dotfiles kept with stow) is written where it
    /// points and stays a link, as `connections.toml` and the session always were; the file it
    /// points to is private, and no temporary file is left beside the link or the file.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn a_private_record_that_is_a_link_is_written_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles").join("trusted-things");
        fs::create_dir(real.parent().unwrap()).unwrap();
        fs::write(&real, "old\n").unwrap();
        let record = dir.path().join("state").join("trusted-things");
        let _lock = lock_beside(&record).unwrap();
        fs::soft_link("../dotfiles/trusted-things", &record).unwrap();
        replace(&record, b"new\n", NewFile::Private).unwrap();
        assert!(fs::symlink_metadata(&record).unwrap().file_type().is_symlink(), "the link stays");
        assert_eq!(fs::read_to_string(&real).unwrap(), "new\n");
        assert_eq!(paths::mode(&real), Some(0o600));
        assert!(temporary_files(&record, NewFile::Private.suffix()).is_empty());
        assert!(temporary_files(&real, NewFile::Private.suffix()).is_empty());
    }

    /// Writes under way at once each have their own file; those of a process that is gone are
    /// removed, also a read-only one, and those of one that runs (this one) and other files are
    /// left alone.
    #[test]
    fn each_write_has_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.sql");
        let stale = dir.path().join(".x.sql.4294967295-0.kvero-save");
        let running = dir.path().join(format!(".x.sql.{}-999999999.kvero-save", std::process::id()));
        let other = dir.path().join(".x.sql.kvero-save");
        for f in [&stale, &running, &other] {
            fs::write(f, "theirs").unwrap();
        }
        // As a temporary file is that took the attribute of the read-only file it was to replace.
        let mut read_only = fs::metadata(&stale).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&stale, read_only).unwrap();
        let a = Replacement::create(&path, ".kvero-save", false).unwrap();
        let b = Replacement::create(&path, ".kvero-save", true).unwrap();
        assert_ne!(a.part(), b.part());
        assert!(!stale.exists(), "the gone process's file is removed");
        assert_eq!(fs::read_to_string(&running).unwrap(), "theirs");
        assert_eq!(fs::read_to_string(&other).unwrap(), "theirs");
        if let Some(m) = paths::mode(b.part()) {
            assert_eq!(m, 0o600);
        }
        if !kvero_testkit::skip_under_wine(NO_DACL) {
            assert_ne!(paths::is_private(b.part()), Some(false));
        }
        let mut found = temporary_files(&path, ".kvero-save");
        found.sort();
        let mut expected = vec![a.part().to_path_buf(), b.part().to_path_buf(), running];
        expected.sort();
        assert_eq!(found, expected);
        drop((a, b));
        assert_eq!(temporary_files(&path, ".kvero-save").len(), 1, "a write dropped unfinished leaves nothing");
    }

    /// A folder of its own for one test, private and empty.
    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        paths::create_private_dir(dir.path()).unwrap();
        dir
    }

    /// A private file stays private when it is replaced like the file it was (a saved `.sql`
    /// file).
    #[test]
    fn replacing_a_file_keeps_its_permissions() {
        let dir = folder();
        let path = dir.path().join("x.sql");
        drop(paths::create_private_file(&path).unwrap());
        replace(&path, b"SELECT 1;", NewFile::LikeExisting).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "SELECT 1;");
        if let Some(m) = paths::mode(&path) {
            assert_eq!(m, 0o600);
        }
    }

    /// Q13: `LikeExisting` keeps whatever the old file allowed (read only here), and gives a new
    /// file the mode any new file gets; `Private` makes the file the user's alone, also when the
    /// old one was readable by others. No temporary file is left.
    #[test]
    fn a_new_file_is_private_or_like_the_old_one() {
        let dir = folder();
        let usual = dir.path().join("usual");
        fs::write(&usual, "").unwrap();

        let read_only = dir.path().join("read-only.sql");
        fs::write(&read_only, "old").unwrap();
        let mut p = fs::metadata(&read_only).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&read_only, p).unwrap();
        replace(&read_only, b"new", NewFile::LikeExisting).unwrap();
        assert_eq!(fs::read_to_string(&read_only).unwrap(), "new");
        assert!(fs::metadata(&read_only).unwrap().permissions().readonly());

        let new = dir.path().join("new.sql");
        replace(&new, b"new", NewFile::LikeExisting).unwrap();
        assert_eq!(paths::mode(&new), paths::mode(&usual));
        assert_eq!(paths::is_private(&new), paths::is_private(&usual));

        let open = dir.path().join("session");
        fs::write(&open, "old").unwrap();
        replace(&open, b"new", NewFile::Private).unwrap();
        assert_eq!(fs::read_to_string(&open).unwrap(), "new");
        if let Some(m) = paths::mode(&open) {
            assert_eq!(m, 0o600);
        }
        if !kvero_testkit::skip_under_wine(NO_DACL) {
            assert_ne!(paths::is_private(&open), Some(false));
        }
        let mut names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["new.sql", "read-only.sql", "session", "usual"]);
    }

    /// A link that another user made in a folder everyone can write to is not followed: a file
    /// saved there would replace whatever the link leads to. The link here is the test's own, in
    /// the system's folder for temporary files, and is asked about as somebody else would meet it.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn a_link_another_user_planted_is_not_followed() {
        use crate::paths::unix::{is_planted_for, owner};
        let dir = folder();
        let real = dir.path().join("mine.sql");
        fs::write(&real, "keep").unwrap();
        let shared = std::env::temp_dir();
        let planted = tempfile::Builder::new().prefix("kvero-test-link-").make_in(&shared, |p| fs::soft_link(&real, p)).unwrap();
        let link = planted.path();
        let me = owner(&fs::symlink_metadata(link).unwrap());
        let other = me + 1;
        // One's own link works there as anywhere.
        assert_eq!(link_target(link).unwrap(), real);
        if owner(&fs::metadata(&shared).unwrap()) == me || paths::mode(&shared).is_none_or(|m| m & 0o002 == 0) {
            eprintln!("skipped: {} is not a folder that several users share", shared.display());
            return;
        }
        let e = end_of_links(link, |dir, m| is_planted_for(other, dir, m)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let text = e.to_string();
        assert!(text.contains(&link.display().to_string()) && text.contains(&real.display().to_string()), "{text}");
        // Also behind a link that may be followed.
        let first = dir.path().join("first");
        fs::soft_link(link, &first).unwrap();
        let e = end_of_links(&first, |dir, m| is_planted_for(other, dir, m)).unwrap_err();
        assert!(e.to_string().starts_with(&link.display().to_string()), "{e}");
        // In a folder of the user's alone a link is followed whoever made it.
        fs::remove_file(&first).unwrap();
        fs::soft_link(&real, &first).unwrap();
        assert_eq!(end_of_links(&first, |dir, m| is_planted_for(other, dir, m)).unwrap(), real);
    }

    /// Q13: through a chain of symbolic links (relative and absolute), the file at its end is
    /// replaced and every link stays a link; a link whose file is missing gets the file where it
    /// points. Links that lead round in a circle are an error, and nothing is written.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn a_symbolic_link_stays_a_link() {
        let dir = folder();
        let real = dir.path().join("dotfiles").join("connections.toml");
        paths::create_private_dir(real.parent().unwrap()).unwrap();
        fs::write(&real, "old").unwrap();
        let first = dir.path().join("first");
        fs::soft_link("dotfiles/connections.toml", &first).unwrap();
        let second = dir.path().join("second");
        fs::soft_link(&first, &second).unwrap();
        for (link, new) in [(&second, NewFile::Private), (&first, NewFile::LikeExisting)] {
            replace(link, format!("{new:?}").as_bytes(), new).unwrap();
            assert_eq!(fs::read_to_string(&real).unwrap(), format!("{new:?}"));
            for l in [&first, &second] {
                assert!(fs::symlink_metadata(l).unwrap().file_type().is_symlink(), "{new:?} {}", l.display());
            }
            if let Some(m) = paths::mode(&real) {
                assert_eq!(m, 0o600, "{new:?}");
            }
        }

        let dangling = dir.path().join("dangling");
        fs::soft_link("dotfiles/settings.toml", &dangling).unwrap();
        replace(&dangling, b"made", NewFile::Private).unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(dir.path().join("dotfiles").join("settings.toml")).unwrap(), "made");

        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::soft_link("b", &a).unwrap();
        fs::soft_link("a", &b).unwrap();
        let e = replace(&a, b"lost", NewFile::Private).unwrap_err();
        assert!(e.to_string().ends_with("too many levels of symbolic links"), "{e}");
        assert!(fs::symlink_metadata(&a).unwrap().file_type().is_symlink());
        let mut names: Vec<_> = fs::read_dir(real.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["connections.toml", "settings.toml"], "no temporary file is left");
    }
}
