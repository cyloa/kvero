//! Where the colours come from, and noticing when they change: our `colors.toml` being
//! written, or, on Linux and the other Unixes, Omarchy switching themes (replacing
//! `~/.local/state/omarchy/current/theme`, as Omarchy 4 does, or re-pointing or replacing
//! `~/.config/omarchy/current/theme`, as earlier ones did, or rewriting the files in it).
//! Windows has no Omarchy: there the theme is our `colors.toml` alone.
//!
//! Watching the files is the system's business: `inotify.rs` on Linux, `windows.rs`
//! (`ReadDirectoryChangesW`) on Windows. Where no port provides it yet (`unsupported.rs`),
//! there is no watcher and the theme is the one read at start.

use std::path::{Path, PathBuf};

use crate::paths::{APP, config_home, home};

#[cfg(target_os = "linux")]
mod inotify;
#[cfg(target_os = "linux")]
use inotify as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "linux", windows)))]
use unsupported as sys;

/// The theme file's name, in our config folder and in an Omarchy theme.
const COLORS: &str = "colors.toml";
/// Our theme file, below the config folder.
const OURS: &[&str] = &[APP, COLORS];
/// Omarchy's current theme, below its state folder (Omarchy 4) or the config folder (earlier
/// ones).
const OMARCHY: &[&str] = &["omarchy", "current", "theme", COLORS];

/// Where Omarchy 4 keeps the current theme, below `omarchy/current/theme`: `~/.local/state`,
/// which its scripts name whatever `$XDG_STATE_HOME` says.
fn omarchy_state() -> PathBuf {
    home().join(".local/state")
}

/// The theme files for the config folder `cfg` and Omarchy's state folder `state`, each as the
/// folder it is below and the names that lead from there to it, in the order a theme is read
/// from them: ours, then Omarchy 4's current theme, then an earlier Omarchy's. Windows has no
/// Omarchy: there the theme is ours alone. The watchers watch the folders on the way to each
/// file from this list too, so what is read and what is watched cannot part.
fn sources<'a>(cfg: &'a Path, state: &'a Path) -> Vec<(&'a Path, &'static [&'static str])> {
    let mut v = vec![(cfg, OURS)];
    if !cfg!(windows) {
        v.extend([(state, OMARCHY), (cfg, OMARCHY)]);
    }
    v
}

/// The `colors.toml` files a theme is read from, the first there is (see [`sources`]).
pub fn theme_files() -> Vec<PathBuf> {
    files_in(&config_home(), &omarchy_state())
}

/// [`theme_files`] for the config folder `cfg` and Omarchy's state folder `state`.
fn files_in(cfg: &Path, state: &Path) -> Vec<PathBuf> {
    sources(cfg, state).into_iter().map(|(root, names)| names.iter().fold(root.to_path_buf(), |p, n| p.join(n))).collect()
}

/// The theme files being watched. The watching thread runs until the process ends: an app has
/// one, for as long as it runs.
pub struct ThemeWatcher(());

impl ThemeWatcher {
    /// Calls `notify` (on the watcher's thread) after the theme may have changed; the caller
    /// reads the files again. `None` if the system cannot watch them (no inotify).
    pub fn new(notify: impl Fn() + Send + 'static) -> Option<ThemeWatcher> {
        Self::with_dirs(config_home(), omarchy_state(), notify)
    }

    /// [`ThemeWatcher::new`] for the config folder `cfg` and Omarchy's state folder `state`.
    fn with_dirs(cfg: PathBuf, state: PathBuf, notify: impl Fn() + Send + 'static) -> Option<ThemeWatcher> {
        sys::watch(cfg, state, notify).then_some(ThemeWatcher(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ours first, then Omarchy 4's current theme, then an earlier Omarchy's. Not on Windows,
    /// which has no Omarchy.
    #[cfg(not(windows))]
    #[test]
    fn theme_files_newest_omarchy_first() {
        use std::{env, fs};
        let d = env::temp_dir().join(format!("kvero-theme-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (cfg, state) = (d.join("config"), d.join("state"));
        let first = || files_in(&cfg, &state).into_iter().find_map(|p| fs::read_to_string(p).ok());
        for (dir, src) in [(cfg.join("omarchy/current/theme"), "old"), (state.join("omarchy/current/theme"), "new"), (cfg.join(APP), "ours")] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("colors.toml"), src).unwrap();
            assert_eq!(first().as_deref(), Some(src));
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// On Windows the theme is our own file alone.
    #[cfg(windows)]
    #[test]
    fn theme_files_are_ours_alone() {
        assert_eq!(theme_files(), [crate::paths::config_dir().join("colors.toml")]);
    }
}
