//! Watching the theme files with inotify: the few directories involved, on a small thread that
//! blocks while nothing happens.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{io, thread};

const DEBOUNCE: Duration = Duration::from_millis(150);
/// Entries appearing, vanishing or being replaced in a directory.
const ENTRY_MASK: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_ONLYDIR;
/// ... and files in it being rewritten.
const FILE_MASK: u32 = ENTRY_MASK | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB;
/// The watched directory itself going away.
const SELF_GONE: u32 = libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED;

/// (directory, entry in it that matters, mask): every folder on the way from where each theme
/// file is found ([`super::sources`]) down to the file, watched for the next name on the way,
/// with Omarchy's state folder `state`. So a folder that is made later is picked up once its
/// parent reports it (installing or updating Omarchy while the window is open makes them), a
/// folder removed and another renamed into its place is followed (Omarchy 4's theme switch),
/// and a re-pointed link to a theme too.
fn targets(cfg: &Path, state: &Path) -> Vec<(PathBuf, &'static str, u32)> {
    let mut out = Vec::new();
    for (root, names) in super::sources(cfg, state) {
        let mut dir = root.to_path_buf();
        for (i, &name) in names.iter().enumerate() {
            let mask = if i + 1 == names.len() { FILE_MASK } else { ENTRY_MASK };
            out.push((dir.clone(), name, mask));
            dir.push(name);
        }
    }
    out
}

struct Watches {
    fd: i32,
    cfg: PathBuf,
    state: PathBuf,
    /// (watch descriptor, entry name that matters); a directory can be watched for several.
    wds: Vec<(i32, Vec<u8>)>,
}

impl Watches {
    /// Drops all watches and adds them again, so a replaced or re-pointed directory is followed.
    fn rewatch(&mut self) {
        for (wd, _) in self.wds.drain(..) {
            // SAFETY: plain syscall on our own descriptors.
            unsafe { libc::inotify_rm_watch(self.fd, wd) };
        }
        for (dir, name, mask) in targets(&self.cfg, &self.state) {
            // A symlinked file is edited where it leads: that directory is watched for it too.
            let target = (mask == FILE_MASK).then(|| fs::canonicalize(dir.join(name)).ok()).flatten();
            let real = target.as_deref().and_then(|t| Some((t.parent()?, t.file_name()?.as_bytes())));
            for (dir, name, mask) in [(dir.as_path(), name.as_bytes(), mask)].into_iter().chain(real.map(|(d, n)| (d, n, FILE_MASK))) {
                self.watch(dir, name, mask);
            }
        }
    }

    fn watch(&mut self, dir: &Path, name: &[u8], mask: u32) {
        let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else { return };
        // SAFETY: c is a valid NUL-terminated path. Added to what the directory may already be
        // watched for.
        let wd = unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), mask | libc::IN_MASK_ADD) };
        if wd >= 0 {
            self.wds.push((wd, name.to_vec()));
        }
    }

    /// Reads every queued event; true if one could change the theme.
    fn drain(&self, buf: &mut [u8]) -> bool {
        let mut relevant = false;
        loop {
            // SAFETY: reads at most buf.len() bytes into buf.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return relevant;
            }
            let n = n as usize;
            let mut off = 0;
            while off + 16 <= n {
                let field = |i: usize| u32::from_ne_bytes(buf[off + i..off + i + 4].try_into().unwrap());
                let (wd, mask, len) = (field(0) as i32, field(4), field(12) as usize);
                let raw = &buf[(off + 16).min(n)..(off + 16 + len).min(n)];
                let name = raw.split(|&b| b == 0).next().unwrap_or_default();
                if self.wds.iter().any(|(w, wanted)| *w == wd && (mask & SELF_GONE != 0 || name == wanted.as_slice())) {
                    relevant = true;
                }
                off += 16 + len;
            }
        }
    }
}

/// Starts the thread that watches the theme files below the config folder `cfg` and Omarchy's
/// state folder `state`, and calls `notify` on it after the theme may have changed. False if
/// inotify is not available.
pub(super) fn watch(cfg: PathBuf, state: PathBuf, notify: impl Fn() + Send + 'static) -> bool {
    // SAFETY: plain syscall.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    let mut w = Watches { fd, cfg, state, wds: Vec::new() };
    w.rewatch();
    thread::Builder::new()
        .name("themewatch".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd; blocks until the fd is readable.
                if unsafe { libc::poll(&mut pfd, 1, -1) } < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if w.drain(&mut buf) {
                    // A theme switch rewrites several files and links; reload once.
                    thread::sleep(DEBOUNCE);
                    w.drain(&mut buf);
                    w.rewatch();
                    notify();
                }
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::APP;
    use crate::themewatch::ThemeWatcher;
    use std::env;
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;

    fn wait(rx: &mpsc::Receiver<()>, ms: u64) -> bool {
        let got = rx.recv_timeout(Duration::from_millis(ms)).is_ok();
        while rx.try_recv().is_ok() {}
        got
    }

    /// How long a change may take to be reported. Generous, for a machine under the load of
    /// the whole workspace's tests; a passing test waits only as long as the watcher takes.
    const FIRES_WITHIN: u64 = 5000;

    /// Writes `text` to `path`, and returns only once inotify has reported the file closed.
    /// The report comes with the file's last close, and that need not be this one: a process
    /// another test starts (`fc-match`, the test binary itself) while the file is open holds a
    /// copy of its descriptor until it runs its program, which can be long after this write
    /// under load. Then the watcher of the next step saw a `colors.toml` closed after writing,
    /// and a step meant to stay quiet did not.
    fn write_settled(path: &Path, text: &str) {
        write_settled_with(path, text, || {});
    }

    /// [`write_settled`], with `while_open` run while the file is open.
    fn write_settled_with(path: &Path, text: &str, while_open: impl FnOnce()) {
        use std::io::Write;
        // SAFETY: plain syscall; the descriptor is closed below.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        assert!(fd >= 0);
        let dir = CString::new(path.parent().unwrap().as_os_str().as_bytes()).unwrap();
        // SAFETY: dir is a valid NUL-terminated path.
        assert!(unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), libc::IN_CLOSE_WRITE) } >= 0);
        {
            let mut f = fs::File::create(path).unwrap();
            while_open();
            f.write_all(text.as_bytes()).unwrap();
        }
        let name = path.file_name().unwrap().as_bytes();
        let mut buf = [0u8; 4096];
        'wait: loop {
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut pfd, 1, FIRES_WITHIN as i32 * 2) };
            assert!(ready > 0, "{} was not closed within {} ms", path.display(), FIRES_WITHIN * 2);
            // SAFETY: reads at most buf.len() bytes into buf.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            let n = usize::try_from(n).unwrap_or(0);
            let mut off = 0;
            while off + 16 <= n {
                let len = u32::from_ne_bytes(buf[off + 12..off + 16].try_into().unwrap()) as usize;
                let raw = &buf[(off + 16).min(n)..(off + 16 + len).min(n)];
                if raw.split(|&b| b == 0).next() == Some(name) {
                    break 'wait;
                }
                off += 16 + len;
            }
        }
        // SAFETY: our own descriptor.
        unsafe { libc::close(fd) };
    }

    /// Starts a process that holds a copy of every descriptor of this one for `hold` before
    /// it runs its program, as a process started by another test does for a moment, and
    /// returns once it has them. Join the handle to wait for the process.
    fn hold_descriptors(hold: Duration) -> thread::JoinHandle<()> {
        use std::os::unix::process::CommandExt;
        let mut fds = [0; 2];
        // SAFETY: fds has room for the two descriptors.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let (read, write) = (fds[0], fds[1]);
        let holder = thread::spawn(move || {
            let mut cmd = std::process::Command::new("true");
            // SAFETY: the closure runs in the child between fork and exec and calls only
            // write(2) and nanosleep(2), which are async-signal-safe.
            unsafe {
                cmd.pre_exec(move || {
                    libc::write(write, b"x".as_ptr().cast(), 1);
                    thread::sleep(hold);
                    Ok(())
                });
            }
            let _ = cmd.status();
            // SAFETY: our own descriptor, which the child had a copy of.
            unsafe { libc::close(write) };
        });
        let mut b = [0u8; 1];
        // SAFETY: reads one byte into b; it comes once the child exists.
        assert_eq!(unsafe { libc::read(read, b.as_mut_ptr().cast(), 1) }, 1);
        // SAFETY: our own descriptor.
        unsafe { libc::close(read) };
        holder
    }

    /// The flake of `fires_on_theme_changes` under full parallel load: a theme file written
    /// before the watcher starts, while another process holds a copy of its descriptor, is
    /// reported closed only when that process lets go, after the watcher started; the watcher
    /// then fired, and the step meant to stay quiet failed. The tests' writes now wait for the
    /// last close ([`write_settled`]), so the step stays quiet. Run in a child of its own: the
    /// process holding the descriptors would hold those of the other tests too (a socket
    /// another test closes, say).
    #[test]
    fn a_write_closed_late_by_another_process_stays_out_of_the_next_step() {
        if std::env::var_os("KVERO_TEST_LATE_CLOSE").is_none() {
            let exe = std::env::current_exe().unwrap();
            let st = std::process::Command::new(exe)
                .args(["--exact", "themewatch::inotify::tests::a_write_closed_late_by_another_process_stays_out_of_the_next_step"])
                .env("KVERO_TEST_LATE_CLOSE", "1")
                .status()
                .unwrap();
            assert!(st.success());
            return;
        }
        let cfg = env::temp_dir().join(format!("kvero-themewatch-late-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cfg);
        let theme = cfg.join("omarchy/themes/a");
        fs::create_dir_all(&theme).unwrap();
        let current = cfg.join("omarchy/current");
        fs::create_dir_all(&current).unwrap();
        symlink(&theme, current.join("theme")).unwrap();

        let mut holder = None;
        write_settled_with(&theme.join("colors.toml"), "accent = \"#aaaaaa\"\n", || {
            holder = Some(hold_descriptors(Duration::from_millis(600)));
        });
        let (tx, rx) = mpsc::channel();
        let _w = ThemeWatcher::with_dirs(cfg.clone(), cfg.join("state"), move || tx.send(()).unwrap()).unwrap();
        assert!(!wait(&rx, 1500), "the setup's write was reported to the watcher");
        holder.unwrap().join().unwrap();

        // The watcher itself still sees the file being written.
        write_settled(&theme.join("colors.toml"), "accent = \"#bbbbbb\"\n");
        assert!(wait(&rx, FIRES_WITHIN));
        fs::remove_dir_all(&cfg).unwrap();
    }

    /// Each theme file is watched in its folder, and each folder on the way to it from where
    /// it is found for the next name: ten watches for the three files.
    #[test]
    fn the_watches_lead_to_the_theme_files() {
        let (cfg, state) = (Path::new("/c"), Path::new("/s"));
        let t = targets(cfg, state);
        assert_eq!(t.len(), 10);
        let files: Vec<PathBuf> = t.iter().filter(|(_, _, m)| *m == FILE_MASK).map(|(d, n, _)| d.join(n)).collect();
        assert_eq!(files, crate::themewatch::files_in(cfg, state));
        for (dir, name, mask) in &t {
            assert!(*mask == FILE_MASK || t.iter().any(|(d, _, _)| *d == dir.join(name)), "{} leads nowhere", dir.join(name).display());
        }
    }

    #[test]
    fn fires_on_theme_changes() {
        let cfg = env::temp_dir().join(format!("kvero-themewatch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&cfg);
        let themes = cfg.join("omarchy/themes");
        for t in ["a", "b"] {
            fs::create_dir_all(themes.join(t)).unwrap();
            write_settled(&themes.join(t).join("colors.toml"), &format!("accent = \"#{t}{t}{t}{t}{t}{t}\"\n"));
        }
        let current = cfg.join("omarchy/current");
        fs::create_dir_all(&current).unwrap();
        symlink(themes.join("a"), current.join("theme")).unwrap();

        let (tx, rx) = mpsc::channel();
        let _w = ThemeWatcher::with_dirs(cfg.clone(), cfg.join("state"), move || tx.send(()).unwrap()).unwrap();

        // Unrelated files stay quiet.
        fs::write(current.join("background"), "x").unwrap();
        fs::write(themes.join("a/waybar.css"), "x").unwrap();
        assert!(!wait(&rx, 400));

        // Omarchy-style switch: new link next to the old one, renamed over it.
        symlink(themes.join("b"), current.join("theme.new")).unwrap();
        fs::rename(current.join("theme.new"), current.join("theme")).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));

        // The new target is watched now, the old one no longer.
        write_settled(&themes.join("b/colors.toml"), "accent = \"#123456\"\n");
        assert!(wait(&rx, FIRES_WITHIN));
        write_settled(&themes.join("a/colors.toml"), "accent = \"#654321\"\n");
        assert!(!wait(&rx, 400));

        // Our own override, in a folder that did not exist when watching started.
        fs::create_dir(cfg.join(APP)).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        fs::write(cfg.join(APP).join("settings.toml"), "").unwrap();
        assert!(!wait(&rx, 400));
        write_settled(&cfg.join(APP).join("colors.toml"), "background = \"#000000\"\n");
        assert!(wait(&rx, FIRES_WITHIN));

        fs::remove_dir_all(&cfg).unwrap();
    }

    /// Omarchy 4's switch, as `omarchy-theme-set` makes it in its state folder: the next theme
    /// staged beside the current one, which is removed, and renamed into its place.
    #[test]
    fn fires_on_omarchy_4_theme_changes() {
        let d = env::temp_dir().join(format!("kvero-themewatch4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (cfg, current) = (d.join("config"), d.join("state/omarchy/current"));
        fs::create_dir_all(&cfg).unwrap();
        fs::create_dir_all(current.join("theme")).unwrap();
        write_settled(&current.join("theme/colors.toml"), "background = \"#1e1e2e\"\n");

        let (tx, rx) = mpsc::channel();
        let _w = ThemeWatcher::with_dirs(cfg, d.join("state"), move || tx.send(()).unwrap()).unwrap();

        let next = current.join("next-theme");
        fs::create_dir(&next).unwrap();
        // Settled too: renamed into place below, a late close would be reported there.
        write_settled(&next.join("colors.toml"), "background = \"#eff1f5\"\n");
        fs::write(current.join("theme/kitty.conf"), "x").unwrap();
        assert!(!wait(&rx, 400));

        fs::remove_dir_all(current.join("theme")).unwrap();
        fs::rename(&next, current.join("theme")).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        write_settled(&current.join("theme/colors.toml"), "background = \"#ffffff\"\n");
        assert!(wait(&rx, FIRES_WITHIN));

        fs::remove_dir_all(&d).unwrap();
    }
}
