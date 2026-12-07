//! Watching the theme files where no port provides it yet: there is no watcher, so a changed
//! theme shows after the next start.

use std::path::PathBuf;

/// Watches nothing: false, as when inotify is not available on Linux.
pub(super) fn watch(_cfg: PathBuf, _state: PathBuf, _notify: impl Fn() + Send + 'static) -> bool {
    false
}
