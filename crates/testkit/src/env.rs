//! The environment a child process of a test runs in: folders of its own under the test's
//! temporary folder, and nothing of the caller's environment but `PATH`. So a `kvero` started
//! by a test never reads the user's config, state, `~/.ssh`, SSH agent or keyring, nor the
//! machine's known_hosts files in `/etc/ssh`, and does not depend on what the shell that ran
//! `cargo test` had set (`SSL_CERT_FILE`, `USER`, `CLAUDECODE`, `KVERO_*`).
//!
//! On Windows a child cannot run on `PATH` alone: Winsock and much else need `SystemRoot`, so
//! the few variables that say where Windows is are passed on too. The user's folders there
//! (`USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`) are the child's own under the test's
//! folder, like the XDG ones, which `kvero_platform::paths` honours on Windows as well.

use std::path::Path;
use std::process::Command;

/// The folders [`isolated`] gives a child under its `dir`: the variable and the subfolder. On
/// Windows [`WINDOWS_FOLDERS`] as well.
pub const FOLDERS: [(&str, &str); 5] =
    [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("XDG_RUNTIME_DIR", "run")];

/// The user's folders of Windows that [`isolated`] gives a child there, below `dir`. `TMP`
/// goes with `TEMP`.
pub const WINDOWS_FOLDERS: [(&str, &str); 4] =
    [("USERPROFILE", "home"), ("APPDATA", "home/AppData/Roaming"), ("LOCALAPPDATA", "home/AppData/Local"), ("TEMP", "tmp")];

/// What a child on Windows needs of the caller's environment besides `PATH`: where Windows
/// is (`SystemRoot`, without which Winsock fails), how programs are found and started, and
/// what the machine is. None of it names a folder of the user's.
pub const WINDOWS_PASSED: [&str; 9] =
    ["SystemRoot", "windir", "SystemDrive", "ComSpec", "PATHEXT", "ProgramData", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "OS"];

/// Gives `cmd` an environment of its own under `dir`: `HOME` is `dir/home`, the XDG folders are
/// `dir/config`, `dir/state`, `dir/cache` and `dir/run` (all made here), the keyring is off, there
/// is no SSH agent (an empty `SSH_AUTH_SOCK`, which on Windows also keeps the child from the
/// system's agent pipe), and the machine's known_hosts files are none (an empty
/// `KVERO_GLOBAL_KNOWN_HOSTS`). Of the caller's environment only `PATH` is passed on, and on
/// Windows the variables of [`WINDOWS_PASSED`], with the user's folders of
/// [`WINDOWS_FOLDERS`] under `dir` too. A test sets what it needs after this, which this does
/// not undo.
pub fn isolated<'a>(cmd: &'a mut Command, dir: &Path) -> &'a mut Command {
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    let windows: &[(&str, &str)] = if cfg!(windows) { &WINDOWS_FOLDERS } else { &[] };
    for &(var, sub) in FOLDERS.iter().chain(windows) {
        let folder = dir.join(sub);
        std::fs::create_dir_all(&folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
        if var == "TEMP" {
            cmd.env("TMP", &folder);
        }
        cmd.env(var, folder);
    }
    if cfg!(windows) {
        for var in WINDOWS_PASSED {
            if let Some(v) = std::env::var_os(var) {
                cmd.env(var, v);
            }
        }
    }
    cmd.env("KVERO_GLOBAL_KNOWN_HOSTS", "");
    cmd.env("SSH_AUTH_SOCK", "");
    cmd.env("KVERO_KEYRING", "off")
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    /// B33: a child of a test reads none of the machine's known_hosts files, as it reads none
    /// of the user's: the app takes an empty `KVERO_GLOBAL_KNOWN_HOSTS` for no files, where
    /// it would otherwise read `/etc/ssh/ssh_known_hosts`.
    #[test]
    fn a_child_reads_no_known_hosts_of_the_machine() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("true");
        isolated(&mut cmd, dir.path());
        let set = |var: &str| cmd.get_envs().find(|(k, _)| *k == OsStr::new(var)).and_then(|(_, v)| v);
        assert_eq!(set("KVERO_GLOBAL_KNOWN_HOSTS"), Some(OsStr::new("")));
        assert_eq!(set("KVERO_KEYRING"), Some(OsStr::new("off")));
        assert_eq!(set("HOME"), Some(dir.path().join("home").as_os_str()));
        if cfg!(windows) {
            assert_eq!(set("USERPROFILE"), Some(dir.path().join("home").as_os_str()));
            assert_eq!(set("TMP"), Some(dir.path().join("tmp").as_os_str()));
            assert!(set("SystemRoot").is_some(), "Winsock needs it");
        }
    }

    /// The child's own folders are where it looks: run on Windows (`cmd /c echo`), where the
    /// variables matter most, it sees `%USERPROFILE%` under the test's folder and Windows'
    /// own folder.
    #[cfg(windows)]
    #[test]
    fn a_child_on_windows_runs_in_its_own_profile() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("cmd");
        isolated(&mut cmd, dir.path()).args(["/c", "echo %USERPROFILE%^|%SystemRoot%"]);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        let (profile, root) = text.trim().split_once('|').unwrap();
        assert_eq!(std::path::Path::new(profile), dir.path().join("home"));
        assert!(!root.contains('%'), "{root}");
    }
}
