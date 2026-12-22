//! The Unix side of [`super`], which the other systems that are not Windows share: the XDG
//! folders below `$HOME`, private files by their permission bits (0600, 0700 for a folder),
//! and replacing a file by `rename(2)`. A system without permission bits gets its files with
//! the system's defaults, and no answer to whether they are private.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::APP;

pub(super) fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub(super) fn default_config_home() -> PathBuf {
    home().join(".config")
}

pub(super) fn default_state_dir() -> PathBuf {
    home().join(".local/state").join(APP)
}

pub(super) fn default_cache_dir() -> PathBuf {
    home().join(".cache").join(APP)
}

/// `run` in the cache, which honours `$XDG_CACHE_HOME`.
pub(super) fn fallback_runtime_dir() -> PathBuf {
    super::cache_dir().join("run")
}

/// The folder has one name only.
pub(super) fn fallback_runtime_dir_long() -> PathBuf {
    fallback_runtime_dir()
}

/// The token cache the Azure SDKs share, `.IdentityService`: in the home folder for the
/// SDKs for Python and JavaScript ("TokenCachePersistenceOptions" on Microsoft Learn), and in
/// .NET's local application data folder for Azure PowerShell (Az.Accounts'
/// `MsalCacheHelperProvider`), which is `$XDG_DATA_HOME` or `~/.local/share` on Linux, and on
/// macOS `~/Library/Application Support` from .NET 8 on ("GetFolderPath behavior on Unix",
/// .NET 8 breaking changes).
pub(super) fn identity_service_dirs() -> Vec<PathBuf> {
    let data = super::xdg("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"));
    let mut v = vec![home().join(".IdentityService"), data.join(".IdentityService")];
    if cfg!(target_os = "macos") {
        v.push(home().join("Library/Application Support/.IdentityService"));
    }
    v
}

/// The path is in that form already.
pub(super) fn posix_form(path: &Path) -> String {
    path.display().to_string()
}

/// No agent listens where no variable names it.
pub(super) fn system_ssh_agent() -> Option<PathBuf> {
    None
}

pub(super) fn system_known_hosts() -> Vec<PathBuf> {
    if cfg!(unix) { vec![PathBuf::from("/etc/ssh/ssh_known_hosts"), PathBuf::from("/etc/ssh/ssh_known_hosts2")] } else { Vec::new() }
}

/// Where Linux distributions put the bundle; the other systems name it by `$SSL_CERT_FILE`.
pub(super) fn system_ca_bundles() -> Vec<PathBuf> {
    let files: &[&str] = if cfg!(target_os = "linux") {
        &["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/ca-bundle.pem", "/etc/ssl/cert.pem"]
    } else {
        &[]
    };
    files.iter().map(PathBuf::from).collect()
}

/// Gives `path` the permission bits `bits`.
fn set_mode(path: &Path, bits: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(bits))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, bits);
        Ok(())
    }
}

/// `path` for the user alone: 0700 for a folder, 0600 for a file.
pub(super) fn make_private(path: &Path, dir: bool) -> io::Result<()> {
    set_mode(path, if dir { 0o700 } else { 0o600 })
}

/// An existing file for the user alone (0600).
pub(super) fn make_existing_private(path: &Path) -> io::Result<()> {
    set_mode(path, 0o600)
}

/// Opens `path` for writing, made 0600 when it is new: only when it is new with `new_only`;
/// `truncate` empties one that exists.
pub(super) fn open_private(path: &Path, new_only: bool, truncate: bool) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true);
    if new_only {
        o.create_new(true);
    } else {
        o.create(true).truncate(truncate);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

pub(super) fn mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).ok().map(|m| m.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// No permission bit for the group or others.
pub(super) fn is_private(path: &Path) -> io::Result<bool> {
    mode(path).map(|m| m & 0o077 == 0).ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no permission bits to read"))
}

/// The permission bits (or what the system keeps of them).
pub(super) struct Access(fs::Permissions);

pub(super) fn access(path: &Path) -> Option<Access> {
    fs::metadata(path).ok().map(|m| Access(m.permissions()))
}

impl Access {
    pub(super) fn apply(&self, file: &fs::File, _path: &Path) -> io::Result<()> {
        file.set_permissions(self.0.clone())
    }
}

pub(super) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Whether the symbolic link with metadata `link` in folder `dir` may be one another user
/// planted there for this one to write through.
pub(super) fn is_planted(dir: &Path, link: &fs::Metadata) -> io::Result<bool> {
    #[cfg(unix)]
    {
        // SAFETY: geteuid cannot fail.
        is_planted_for(unsafe { libc::geteuid() }, dir, link)
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, link);
        Ok(false)
    }
}

/// [`is_planted`] as user `user` meets the link.
#[cfg(unix)]
pub(super) fn is_planted_for(user: u32, dir: &Path, link: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let folder = fs::metadata(dir)?;
    Ok(planted(user, owner(link), owner(&folder), folder.permissions().mode()))
}

#[cfg(unix)]
pub(super) fn owner(m: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::uid(m)
}

/// The rule of Linux's `fs.protected_symlinks`: in a folder others can write to, only the links
/// of the user and of the folder's owner are followed. Linux asks for the sticky bit as well, as
/// `/tmp` has it; a folder everyone can write to without it is no safer, so it counts here too.
#[cfg(unix)]
fn planted(user: u32, link: u32, folder: u32, folder_mode: u32) -> bool {
    let everyone = folder_mode & 0o002 != 0;
    let sticky_group = folder_mode & 0o1020 == 0o1020;
    (everyone || sticky_group) && link != user && link != folder
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_links_of_strangers_in_shared_folders_are_planted() {
        let (me, stranger, root) = (1000, 1001, 0);
        for shared in [0o1777, 0o777, 0o1775, 0o707] {
            assert!(planted(me, stranger, root, shared), "{shared:o}");
            assert!(planted(me, stranger, me, shared), "{shared:o}");
            assert!(!planted(me, me, root, shared), "one's own link, {shared:o}");
            assert!(!planted(me, root, root, shared), "the link of the folder's owner, {shared:o}");
        }
        // Where only a group without the sticky bit, or nobody else, can write.
        for own in [0o700, 0o755, 0o775, 0o1755] {
            assert!(!planted(me, stranger, me, own) && !planted(me, root, me, own), "{own:o}");
        }
    }
}
