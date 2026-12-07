//! Where Kvero keeps its files, and making the ones that hold customer data private.
//!
//! On Unix the folders are the XDG ones, and private means mode 0600 (0700 for a folder)
//! (`paths/unix.rs`). On Windows the config is in the roaming application data folder and the
//! rest in the local one, as the shell's known folders name them, and private means a
//! protected DACL that gives the user alone access (`paths/windows.rs`); the XDG variables are
//! honoured there too when they are set to absolute paths, so a test (or a user who wants it)
//! moves every folder the same way on both systems. Elsewhere the folders are Unix's and files
//! get the system's defaults.
//!
//! The files a process makes for itself in a folder others use too (a temporary file, the system
//! ssh's config, the Local scratch database) are named by the process, so those of one that is
//! gone are found and removed ([`owned_file`], `paths/owned.rs`). A file that is written whole is
//! replaced through such a temporary file, following symbolic links ([`replace`],
//! `paths/replacement.rs`).

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod owned;
mod replacement;
pub use owned::{Held, owned_file};
pub use replacement::{NewFile, Replacement, link_target, replace, temporary_files};

#[cfg(not(windows))]
mod unix;
#[cfg(not(windows))]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

/// Our folder below each of the XDG folders.
pub(crate) const APP: &str = "kvero";

/// The user's home folder: `$HOME` on Unix. On Windows `%USERPROFILE%`, where Windows'
/// OpenSSH keeps `.ssh`; `HOME` is not read there, since MSYS2 and Cygwin shells set it to
/// folders of their own, which would part our `~/.ssh` from the system's `ssh`.
pub fn home() -> PathBuf {
    sys::home()
}

/// `$var` when it is an absolute path.
fn xdg(var: &str) -> Option<PathBuf> {
    env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// The user's config folder (`$XDG_CONFIG_HOME`, or `~/.config`; on Windows the roaming
/// application data folder), which holds ours and other programs' too: the theme files are
/// looked for in both.
pub(crate) fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME").unwrap_or_else(sys::default_config_home)
}

/// `connections.toml`, `settings.toml` and `colors.toml` live here.
pub fn config_dir() -> PathBuf {
    config_home().join(APP)
}

/// History and the saved session: `$XDG_STATE_HOME/kvero`, or `~/.local/state/kvero`;
/// on Windows `kvero\state` in the local application data folder.
pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME").map_or_else(sys::default_state_dir, |p| p.join(APP))
}

/// `$XDG_CACHE_HOME/kvero`, or `~/.cache/kvero`; on Windows `kvero\cache` in the
/// local application data folder.
pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME").map_or_else(sys::default_cache_dir, |p| p.join(APP))
}

/// The Local scratch database and tunnel sockets: below `$XDG_RUNTIME_DIR`, which is gone at
/// logout. Without it a folder of our own takes its place, which nothing empties at logout, so
/// the files of a process that is gone are removed by whoever comes next: on Unix `run` in the
/// cache. Windows has no such session folder: there it is `kvero\run` in the local
/// application data folder, apart from the cache (which users and cleaners empty) and out of
/// `%TEMP%` (which may be shared or redirected). Whoever makes it makes it private.
///
/// On Windows the path must hold no space and no `%`, as the system ssh backend writes it
/// unquoted into a ProxyCommand that ssh.exe starts without a shell: a profile folder like
/// `C:\Users\Jane Doe` is named by its short (8.3) name there, where the volume has
/// them; where it has none the path stays as it is, and the ssh side says why it refuses it.
pub fn runtime_dir() -> PathBuf {
    session_runtime_dir().map_or_else(sys::fallback_runtime_dir, |p| p.join(APP))
}

/// Every name [`runtime_dir`] goes by, for rules that have to match whichever one a program
/// uses: the folder itself, and on Windows its long name too where [`runtime_dir`] gives the
/// short one.
pub fn runtime_dir_names() -> Vec<PathBuf> {
    let mut names = vec![runtime_dir()];
    if session_runtime_dir().is_none() {
        names.push(sys::fallback_runtime_dir_long());
    }
    names.dedup();
    names
}

/// Whether [`runtime_dir`] is our own folder, as `XDG_RUNTIME_DIR` is not set (on Windows
/// always, unless a test sets it): the sandbox snippet of `kvero mcp --print-config` cannot
/// then hide the session's sockets by denying the runtime folder.
pub fn runtime_dir_is_fallback() -> bool {
    session_runtime_dir().is_none()
}

/// The session's own runtime folder (`$XDG_RUNTIME_DIR`), where the D-Bus, Wayland and agent
/// sockets live; `None` without one. Windows has none (its agent is a named pipe), so there it
/// is `None` unless the variable is set.
pub fn session_runtime_dir() -> Option<PathBuf> {
    xdg("XDG_RUNTIME_DIR")
}

/// The control socket `kvero mcp` connects to (PLAN-MCP section 2).
pub fn control_socket() -> PathBuf {
    runtime_dir().join("control.sock")
}

/// The user's `~/.ssh`.
pub fn ssh_dir() -> PathBuf {
    home().join(".ssh")
}

/// The SSH agent to ask for keys: the one `$SSH_AUTH_SOCK` names, none when it is set but
/// empty (as for a test's child, which must not reach the user's agent), and when it is not
/// set the system's own where it has one that sets no variable: on Windows the named pipe of
/// the OpenSSH agent service. Whether anything listens there is for the caller to find out.
pub fn ssh_agent() -> Option<PathBuf> {
    match env::var_os("SSH_AUTH_SOCK") {
        Some(s) if s.is_empty() => None,
        Some(s) => Some(PathBuf::from(s)),
        None => sys::system_ssh_agent(),
    }
}

/// The folders where Microsoft's tools keep a sign-in to Azure: with what is in them a command
/// gets the user's tokens without Kvero, so an MCP client's sandbox hides them and
/// `kvero mcp --check-sandbox` tries them (PLAN-MCP section 8). They are only named here,
/// never read. Each as Microsoft documents it (2026-12-03):
///
/// - the Azure CLI's: `~/.azure`, or `$AZURE_CONFIG_DIR` ("azure-cli-configuration"); its
///   token cache is a plain file on Linux and macOS ("msal-based-azure-cli");
/// - the Azure Developer CLI's (azd): `~/.azd`, or `$AZD_CONFIG_DIR` ("azd-config"), whose
///   `auth` folder holds its token cache, plain on Unix (azd's source, `pkg/auth`);
/// - Azure PowerShell's: `~/.Azure`, which holds its contexts and a service principal's
///   secret ("context-persistence", "authenticate-noninteractive");
/// - the token cache the Azure SDKs share, `.IdentityService`, which falls back to a plain
///   file where the system's keyring is not to be had: where, `paths/unix.rs` and
///   `paths/windows.rs` say.
///
/// On a system that ignores case `~/.azure` and `~/.Azure` are one folder, named twice.
///
/// Both tools take their variable's value as it is (the CLI's `os.getenv('AZURE_CONFIG_DIR')
/// or expanduser('~/.azure')`, azd's `os.Getenv`): an empty one is not set, and a relative one,
/// also one that starts with a `~` no shell expanded, is a folder under the folder the tool
/// runs in. Such a folder is named here under the folder Kvero runs in, which is right only
/// where the tool runs in the same one: [`azure_relative_dirs`] says which variables are
/// relative, so that the sandbox's check and its settings can warn (the second review of
/// 2026-12-03).
pub fn azure_sign_in_dirs() -> Vec<PathBuf> {
    let home = home();
    let set = |var: &str| {
        let value = PathBuf::from(env::var_os(var).filter(|v| !v.is_empty())?);
        if value.is_absolute() { Some(value) } else { env::current_dir().ok().map(|cwd| cwd.join(value)) }
    };
    let mut v = vec![home.join(".azure")];
    v.extend(set("AZURE_CONFIG_DIR"));
    v.push(home.join(".azd"));
    v.extend(set("AZD_CONFIG_DIR"));
    v.push(home.join(".Azure"));
    v.extend(sys::identity_service_dirs());
    let mut seen = Vec::new();
    v.retain(|d| {
        let new = !seen.contains(d);
        seen.push(d.clone());
        new
    });
    v
}

/// The variables that move a folder of [`azure_sign_in_dirs`] to one relative to the folder
/// the tool runs in, each with its value: a sandbox rule can name such a folder only for one
/// working directory, so it cannot be denied wherever the tool may run.
pub fn azure_relative_dirs() -> Vec<(&'static str, String)> {
    ["AZURE_CONFIG_DIR", "AZD_CONFIG_DIR"]
        .into_iter()
        .filter_map(|var| {
            let value = env::var_os(var).filter(|v| !v.is_empty())?;
            (!Path::new(&value).is_absolute()).then(|| (var, value.to_string_lossy().into_owned()))
        })
        .collect()
}

/// The machine's own known_hosts files, which an administrator keeps for every user of the
/// machine and OpenSSH reads after the user's own (its default `GlobalKnownHostsFile`):
/// `/etc/ssh/ssh_known_hosts` and `/etc/ssh/ssh_known_hosts2` on Unix,
/// `ssh_known_hosts` and `ssh_known_hosts2` in `%ProgramData%\ssh` on Windows, none elsewhere.
/// They are only ever read.
///
/// `$KVERO_GLOBAL_KNOWN_HOSTS`, when set, names the files instead, as a list written the way
/// `PATH` is, and none when it is empty: a test runs the app with it empty, so that the run
/// reads none of the machine's files.
pub fn global_known_hosts() -> Vec<PathBuf> {
    match env::var_os("KVERO_GLOBAL_KNOWN_HOSTS") {
        Some(list) => env::split_paths(&list).filter(|p| !p.as_os_str().is_empty()).collect(),
        None => sys::system_known_hosts(),
    }
}

/// Files of the system's trusted CA certificates (PEM), in the order to try, for verifying a
/// database server's TLS certificate: `$SSL_CERT_FILE`, then where Linux distributions put
/// them. Windows keeps its roots in a certificate store instead, which
/// [`crate::certs::system_roots`] reads; there only `$SSL_CERT_FILE` names a file.
pub fn ca_bundles() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = env::var_os("SSL_CERT_FILE").map(PathBuf::from).into_iter().collect();
    v.extend(sys::system_ca_bundles());
    v
}

/// `~` and `~/…` at the start of a path typed by the user; on Windows `~\…` as well (its
/// separators).
pub fn expand_tilde(path: &str) -> PathBuf {
    expand_tilde_with(path, &home())
}

/// [`expand_tilde`] with `home` as the home folder: for a caller that is told where it is (the
/// SSH environment of a test, say) rather than asking the system.
pub fn expand_tilde_with(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with(std::path::is_separator) => home.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

/// `path` in the POSIX form: as it is on Unix. On Windows with `/` for its separators, and a
/// rooted drive as a first folder in lower case (`C:\Users\me` is `/c/Users/me`), the form Git
/// Bash and Claude Code turn a Windows path into before they match it against a rule; a verbatim
/// path's `\\?\` goes and a verbatim share's `\\?\UNC\` becomes `//`.
pub fn posix_form(path: &Path) -> String {
    sys::posix_form(path)
}

/// Windows' form of [`posix_form`]: `\` as `/`, a verbatim UNC prefix (`\\?\UNC\…`) as `//…`,
/// a plain verbatim prefix (`\\?\`) stripped, and a rooted drive (`C:` or `C:\…`) as `/c` or
/// `/c/…`. A drive-relative path (`C:foo`) and a share (`\\server\share`) keep all but their
/// separators.
#[cfg(any(windows, test))]
fn windows_posix_form(s: &str) -> String {
    let s = s.replace('\\', "/");
    let rest = if let Some(after) = s.strip_prefix("//?/") {
        if after.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("UNC/")) {
            return format!("//{}", &after[4..]);
        }
        after
    } else {
        &s
    };
    match rest.as_bytes() {
        [d, b':', tail @ ..] if d.is_ascii_alphabetic() && (tail.is_empty() || tail.starts_with(b"/")) => {
            format!("/{}{}", d.to_ascii_lowercase() as char, &rest[2..])
        }
        _ => rest.to_string(),
    }
}

/// Makes `dir` and its parents; `dir` itself is for the user alone (0700; on Windows a DACL
/// that what is made inside inherits), also when it existed.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    sys::make_private(dir, true)
}

/// Opens `path` for writing, made for the user alone (0600) when it is new; `truncate` empties
/// one that exists.
pub fn open_private_file(path: &Path, truncate: bool) -> io::Result<fs::File> {
    sys::open_private(path, false, truncate)
}

/// Creates `path` for writing, for the user alone (0600). It fails when the file exists, so a
/// file this opens is never one another writer has open too.
pub fn create_private_file(path: &Path) -> io::Result<fs::File> {
    sys::open_private(path, true, false)
}

/// Makes an existing file readable and writable by the user alone (0600), as for a database
/// file another library created.
pub fn make_private(path: &Path) -> io::Result<()> {
    sys::make_existing_private(path)
}

/// The permission bits of `path` (`0o600` …), where the system has them. Windows has none:
/// [`is_private`] tells there what matters.
pub fn mode(path: &Path) -> Option<u32> {
    sys::mode(path)
}

/// Whether `path` is for the user alone, as the functions above make files and folders: on
/// Unix no permission bit for the group or others; on Windows a DACL that grants the user
/// alone anything (and for a folder passes that on). `None` where it cannot be told.
pub fn is_private(path: &Path) -> Option<bool> {
    sys::is_private(path).ok()
}

/// Who may use a file, taken from one to give to another that replaces it ([`permissions`]):
/// the permission bits on Unix; on Windows the DACL (inherited from the folder, or the file's
/// own) and the read-only attribute.
pub struct Permissions {
    inner: sys::Access,
}

/// The permissions of the file at `path`, or `None` when there is none (or they cannot be
/// read).
pub fn permissions(path: &Path) -> Option<Permissions> {
    sys::access(path).map(|inner| Permissions { inner })
}

/// Gives `file`, open at `path`, the permissions `p` took from another file.
pub fn set_permissions(file: &fs::File, path: &Path, p: &Permissions) -> io::Result<()> {
    p.inner.apply(file, path)
}

/// Takes the lock file beside the record at `path` (`.<name>.lock`, made empty when it is not
/// there, in a private folder), held until the file returned is dropped: no other process that
/// takes it writes the record meanwhile. For a small record that is read, changed and written
/// back whole ([`replace`]); the caller locks its own threads out apart.
pub fn lock_beside(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir(dir)?;
    }
    let name = path.file_name().map_or_else(|| "record".into(), |n| n.to_string_lossy().into_owned());
    let file = fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_file_name(format!(".{name}.lock")))?;
    file.lock()?;
    Ok(file)
}

/// Renames the file `from` over `to`, replacing it in one step, as `rename(2)` does on Unix.
/// On Windows the old name goes at once also while another program has the old file open,
/// where the file system allows that, a moment in which another program holds it is waited
/// out, and a read-only file is replaced as on Unix (`paths/windows.rs`).
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    sys::replace_file(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path stays as it is on Unix; on Windows a rooted drive becomes a first folder, the
    /// separators `/`, a verbatim path loses its `\\?\`, and a verbatim share becomes `//…`.
    #[test]
    fn a_path_in_the_posix_form() {
        if cfg!(windows) {
            assert_eq!(posix_form(Path::new(r"C:\Users\me\AppData")), "/c/Users/me/AppData");
            assert_eq!(posix_form(Path::new(r"\\?\D:\data")), "/d/data");
            assert_eq!(posix_form(Path::new(r"\\server\share\x")), "//server/share/x");
            assert_eq!(posix_form(Path::new(r"\\?\UNC\server\share\x")), "//server/share/x");
            assert_eq!(posix_form(Path::new(r"C:foo\bar")), "C:foo/bar");
        } else {
            assert_eq!(posix_form(Path::new("/home/me/.local/state/kvero")), "/home/me/.local/state/kvero");
            assert_eq!(posix_form(Path::new(r"C:\x")), r"C:\x");
        }
    }

    /// The Windows rules for [`posix_form`], tested on every system.
    #[test]
    fn windows_paths_in_the_posix_form() {
        assert_eq!(windows_posix_form(r"C:\Users\Me\file"), "/c/Users/Me/file");
        assert_eq!(windows_posix_form("D:"), "/d");
        assert_eq!(windows_posix_form(r"\\?\D:\dir\file"), "/d/dir/file");
        assert_eq!(windows_posix_form(r"\\server\share\dir"), "//server/share/dir");
        assert_eq!(windows_posix_form(r"\\?\UNC\server\share\dir"), "//server/share/dir");
        assert_eq!(windows_posix_form(r"\\?\unc\server\share\dir"), "//server/share/dir");
        assert_eq!(windows_posix_form(r"C:foo\bar"), "C:foo/bar");
    }

    #[test]
    fn tilde_is_the_home_folder_only_at_the_start() {
        let home = home();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/.ssh/id_ed25519"), home.join(".ssh/id_ed25519"));
        assert_eq!(expand_tilde("/a/~/b"), PathBuf::from("/a/~/b"));
        assert_eq!(expand_tilde("~other/x"), PathBuf::from("~other/x"));
        let elsewhere = Path::new("/elsewhere/me");
        assert_eq!(expand_tilde_with("~", elsewhere), elsewhere);
        assert_eq!(expand_tilde_with("~/.ssh/config", elsewhere), elsewhere.join(".ssh/config"));
        assert_eq!(expand_tilde_with("~other/x", elsewhere), PathBuf::from("~other/x"));
    }

    /// B33: the machine's known_hosts files are OpenSSH's defaults, unless
    /// `$KVERO_GLOBAL_KNOWN_HOSTS` names others, or none when it is empty. Each case runs in
    /// a child of its own with the environment it needs, as the test process's environment is
    /// shared by all tests. Only the paths are compared; no file is read.
    #[test]
    fn global_known_hosts_are_the_machines_unless_named() {
        if let Some(want) = env::var_os("KVERO_TEST_GLOBAL_KNOWN_HOSTS") {
            let want: Vec<PathBuf> = env::split_paths(&want).filter(|p| !p.as_os_str().is_empty()).collect();
            assert_eq!(global_known_hosts(), want);
            return;
        }
        let machine =
            if cfg!(unix) { vec![PathBuf::from("/etc/ssh/ssh_known_hosts"), PathBuf::from("/etc/ssh/ssh_known_hosts2")] } else { sys::system_known_hosts() };
        let named = vec![PathBuf::from("/a/known"), PathBuf::from("/b/other known")];
        let exe = env::current_exe().unwrap();
        for (set, want) in [(None, machine), (Some(Vec::new()), Vec::new()), (Some(named.clone()), named)] {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "paths::tests::global_known_hosts_are_the_machines_unless_named"])
                .env("KVERO_TEST_GLOBAL_KNOWN_HOSTS", env::join_paths(&want).unwrap())
                .env_remove("KVERO_GLOBAL_KNOWN_HOSTS");
            if let Some(files) = &set {
                cmd.env("KVERO_GLOBAL_KNOWN_HOSTS", env::join_paths(files).unwrap());
            }
            assert!(cmd.status().unwrap().success(), "KVERO_GLOBAL_KNOWN_HOSTS={set:?}");
        }
    }

    /// Wine keeps no DACL of a file: it shows one made up from the Unix mode bits, whatever
    /// was set.
    pub(super) const NO_DACL: &str = "Wine keeps no DACL of a file, it shows one made up from the Unix mode";

    /// A folder of its own for one test, below the system's temporary folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("kvero-platform-paths-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(windows)]
    #[test]
    fn tilde_takes_a_backslash_on_windows() {
        assert_eq!(expand_tilde(r"~\.ssh\id_ed25519"), home().join(r".ssh\id_ed25519"));
    }

    /// The XDG variables move the folders on every system, when they are absolute; without
    /// them Windows uses its application data folders and has no session runtime folder. Each
    /// case runs in a child of its own, as the environment is shared by all tests.
    #[test]
    fn folders_follow_the_xdg_variables() {
        if let Some(base) = env::var_os("KVERO_TEST_XDG_BASE") {
            let base = PathBuf::from(base);
            if base.as_os_str().is_empty() {
                assert!(runtime_dir_is_fallback());
                assert_eq!(session_runtime_dir(), None);
                assert!(config_dir().ends_with(APP) && config_dir().is_absolute(), "{}", config_dir().display());
                if cfg!(windows) {
                    assert!(state_dir().ends_with(Path::new(APP).join("state")), "{}", state_dir().display());
                    assert!(cache_dir().ends_with(Path::new(APP).join("cache")), "{}", cache_dir().display());
                    assert!(runtime_dir().ends_with(Path::new(APP).join("run")), "{}", runtime_dir().display());
                    // No space or `%` in the runtime folder, unless the volume has no short names.
                    #[cfg(windows)]
                    assert!(
                        !runtime_dir().to_string_lossy().contains([' ', '%']) || windows::plain_name(&windows::local_app_data()) == windows::local_app_data()
                    );
                    // By its short name and its long one, which are the same without a space.
                    #[cfg(windows)]
                    {
                        let long = windows::local_app_data().join(APP).join("run");
                        let both = if runtime_dir() == long { vec![long] } else { vec![runtime_dir(), long] };
                        assert_eq!(runtime_dir_names(), both);
                    }
                } else {
                    assert_eq!(runtime_dir(), cache_dir().join("run"));
                    assert_eq!(runtime_dir_names(), [runtime_dir()]);
                }
                return;
            }
            assert_eq!(config_dir(), base.join("config").join(APP));
            assert_eq!(state_dir(), base.join("state").join(APP));
            assert_eq!(cache_dir(), base.join("cache").join(APP));
            assert_eq!(runtime_dir(), base.join("run").join(APP));
            assert_eq!(session_runtime_dir(), Some(base.join("run")));
            assert_eq!(runtime_dir_names(), [runtime_dir()]);
            assert!(!runtime_dir_is_fallback());
            return;
        }
        let base = env::temp_dir().join("kvero-xdg");
        let exe = env::current_exe().unwrap();
        for set in [true, false] {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "paths::tests::folders_follow_the_xdg_variables"]);
            for (var, sub) in [("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run")] {
                if set {
                    cmd.env(var, base.join(sub));
                } else {
                    cmd.env_remove(var);
                }
            }
            cmd.env("KVERO_TEST_XDG_BASE", if set { base.as_os_str() } else { "".as_ref() });
            assert!(cmd.status().unwrap().success(), "XDG variables set: {set}");
        }
    }

    /// The folders of Azure's sign-ins, by default and as their variables move them. The tools
    /// take a value as it is: a relative one, also one that starts with a `~` no shell
    /// expanded, is a folder under the folder they run in, and is told apart for the warnings
    /// (the second review of 2026-12-03); an empty one is not set. In a child of its own, as
    /// the environment and the working directory are shared by all tests; no folder is read.
    #[test]
    fn azure_sign_ins_are_where_microsoft_documents_them() {
        if let Some(base) = env::var_os("KVERO_TEST_AZURE_BASE") {
            let base = PathBuf::from(base);
            let dirs = azure_sign_in_dirs();
            let home = home();
            for d in [".azure", ".azd", ".Azure"] {
                assert!(dirs.contains(&home.join(d)), "{d}: {dirs:?}");
            }
            if cfg!(windows) {
                assert_eq!(dirs.iter().filter(|d| d.ends_with(".IdentityService")).count(), 1, "{dirs:?}");
            } else {
                assert!(dirs.contains(&home.join(".IdentityService")), "{dirs:?}");
                assert!(dirs.contains(&base.join("data").join(".IdentityService")), "Az PowerShell's, .NET's local data: {dirs:?}");
            }
            let cwd = env::current_dir().unwrap();
            let relative: Vec<&str> = azure_relative_dirs().into_iter().map(|(var, _)| var).collect();
            match env::var("KVERO_TEST_AZURE_SET").as_deref() {
                Ok("absolute") => {
                    assert!(dirs.contains(&base.join("cli")) && dirs.contains(&base.join("azd")), "{dirs:?}");
                    assert!(relative.is_empty(), "{relative:?}");
                }
                Ok("relative") => {
                    for var in ["AZURE_CONFIG_DIR", "AZD_CONFIG_DIR"] {
                        let value = env::var(var).unwrap();
                        assert!(dirs.contains(&cwd.join(&value)), "{var}={value:?}: the tool keeps its sign-in under {cwd:?}, here {dirs:?}");
                    }
                    assert_eq!(relative, ["AZURE_CONFIG_DIR", "AZD_CONFIG_DIR"]);
                }
                _ => {
                    assert!(!dirs.iter().any(|d| d.starts_with(&cwd)), "{dirs:?}");
                    assert!(relative.is_empty(), "{relative:?}");
                }
            }
            let unique: std::collections::HashSet<&PathBuf> = dirs.iter().collect();
            assert_eq!(unique.len(), dirs.len(), "{dirs:?}");
            return;
        }
        let base = scratch("azure");
        let project = base.join("project");
        fs::create_dir_all(&project).unwrap();
        let exe = env::current_exe().unwrap();
        let cases: [(&str, PathBuf, PathBuf); 3] =
            [("absolute", base.join("cli"), base.join("azd")), ("relative", ".azure-work".into(), "~/.azd-work".into()), ("empty", "".into(), "".into())];
        for (case, cli, azd) in cases {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "paths::tests::azure_sign_ins_are_where_microsoft_documents_them"]).current_dir(&project);
            cmd.env("AZURE_CONFIG_DIR", cli).env("AZD_CONFIG_DIR", azd).env("XDG_DATA_HOME", base.join("data"));
            cmd.env("KVERO_TEST_AZURE_BASE", &base).env("KVERO_TEST_AZURE_SET", case);
            assert!(cmd.status().unwrap().success(), "variables {case}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// What the private functions make is the user's alone, and the check tells it from what
    /// is not. On Windows a file another library makes inside a private folder is private too,
    /// by the folder's inherited entry, and the folder's DACL inherits nothing from above.
    #[test]
    fn private_files_and_folders_are_the_users_alone() {
        let top = scratch("private");
        let dir = top.join("a").join("b");
        create_private_dir(&dir).unwrap();
        create_private_dir(&dir).unwrap();
        let made = dir.join("made");
        drop(create_private_file(&made).unwrap());
        assert_eq!(create_private_file(&made).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let opened = dir.join("opened");
        {
            use std::io::Write as _;
            open_private_file(&opened, false).unwrap().write_all(b"12345").unwrap();
            open_private_file(&opened, false).unwrap().write_all(b"ab").unwrap();
            assert_eq!(fs::read(&opened).unwrap(), b"ab345");
            drop(open_private_file(&opened, true).unwrap());
            assert_eq!(fs::read(&opened).unwrap(), b"");
        }
        let library = top.join("library.db");
        fs::write(&library, "x").unwrap();
        make_private(&library).unwrap();
        if kvero_testkit::skip_under_wine(NO_DACL) {
            fs::remove_dir_all(&top).unwrap();
            return;
        }
        for p in [&dir, &made, &opened, &library] {
            if let Some(private) = is_private(p) {
                assert!(private, "{}", p.display());
            }
        }
        if let Some(m) = mode(&dir) {
            assert_eq!(m, 0o700);
        }
        for p in [&made, &opened, &library] {
            if let Some(m) = mode(p) {
                assert_eq!(m, 0o600, "{}", p.display());
            }
        }
        #[cfg(windows)]
        {
            let plain = top.join("plain");
            fs::write(&plain, "x").unwrap();
            assert_eq!(is_private(&plain), Some(false), "a file of the temporary folder is not private");
            let inside = dir.join("inside");
            fs::write(&inside, "x").unwrap();
            assert_eq!(is_private(&inside), Some(true), "a file made inside the private folder");
            assert!(windows::is_protected(&dir).unwrap());
            assert!(!windows::is_protected(&inside).unwrap(), "it inherits");
        }
        fs::remove_dir_all(&top).unwrap();
    }

    /// Permissions taken from one file and given to one that replaces it are the old file's:
    /// on Windows a DACL the old file inherited is inherited again, not the private one the
    /// new file was made with.
    #[test]
    fn permissions_go_from_one_file_to_another() {
        let dir = scratch("permissions");
        let old = dir.join("old");
        fs::write(&old, "old").unwrap();
        let new = dir.join("new");
        let f = create_private_file(&new).unwrap();
        let p = permissions(&old).unwrap();
        set_permissions(&f, &new, &p).unwrap();
        drop(f);
        if kvero_testkit::skip_under_wine(NO_DACL) {
            fs::remove_dir_all(&dir).unwrap();
            return;
        }
        assert_eq!(mode(&new), mode(&old));
        assert_eq!(is_private(&new), is_private(&old));
        #[cfg(windows)]
        assert!(!windows::is_protected(&new).unwrap());
        assert!(permissions(&dir.join("missing")).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A file replaces another that is read-only, or open (as a reader or the other save of a
    /// second window holds it), in one step.
    #[test]
    fn a_file_replaces_one_that_is_read_only_or_open() {
        let dir = scratch("replace");
        let target = dir.join("target");
        fs::write(&target, "old").unwrap();
        let mut p = fs::metadata(&target).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&target, p).unwrap();
        let tmp = dir.join("tmp");
        fs::write(&tmp, "new").unwrap();
        replace_file(&tmp, &target).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert!(!fs::metadata(&target).unwrap().permissions().readonly());
        assert!(!tmp.exists());

        if !kvero_testkit::skip_under_wine("Wine has no POSIX rename semantics: a file that is open cannot be renamed over") {
            let reader = fs::File::open(&target).unwrap();
            fs::write(&tmp, "newer").unwrap();
            replace_file(&tmp, &target).unwrap();
            drop(reader);
            assert_eq!(fs::read_to_string(&target).unwrap(), "newer");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
