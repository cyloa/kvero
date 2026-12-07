//! Watching the theme file on Windows: `ReadDirectoryChangesW` on our config folder, for
//! `colors.toml` being written, made, removed or renamed, and on the folder above it, for our
//! folder itself appearing or going (made after start, removed, renamed). One thread waits on
//! both, and blocks while nothing happens. When neither can be watched for a while (a roaming
//! profile's folder on a share that is away), it tries again every [`RETRY`] until it can.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{ptr, thread};

use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};

use super::COLORS;
use crate::paths::APP;

const DEBOUNCE: Duration = Duration::from_millis(150);
/// How long the thread waits before it tries again to watch folders it could not.
const RETRY: Duration = Duration::from_secs(2);
/// The changes in our folder that matter: files appearing, going or renamed, and written.
const FILE_MASK: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
/// ... and in the folder above: folders appearing, going or renamed.
const DIR_MASK: u32 = FILE_NOTIFY_CHANGE_DIR_NAME;

/// One folder being watched for the entry `name`, with its read under way.
struct Watch {
    dir: HANDLE,
    event: HANDLE,
    /// Where the read under way puts its records; u32s, for their alignment.
    buf: Box<[u32; 1024]>,
    overlapped: Box<OVERLAPPED>,
    name: OsString,
    mask: u32,
}

impl Watch {
    /// Opens `dir` and starts reading its changes; `None` if it is not there.
    fn new(dir: &Path, name: OsString, mask: u32) -> Option<Watch> {
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: wide is a NUL-terminated path; a directory is opened with backup semantics,
        // shared in every way, so it can still be renamed or removed while watched.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: a manual-reset event, unnamed; closed with the watch.
        let event = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        if event.is_null() {
            // SAFETY: our own handle.
            unsafe { CloseHandle(handle) };
            return None;
        }
        // SAFETY: an all-zero OVERLAPPED is its initial state.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed() });
        overlapped.hEvent = event;
        let mut w = Watch { dir: handle, event, buf: Box::new([0; 1024]), overlapped, name, mask };
        w.read().then_some(w)
    }

    /// Starts the next read of the folder's changes.
    fn read(&mut self) -> bool {
        // SAFETY: the buffer and the OVERLAPPED are boxed, so they stay where they are until
        // the read is cancelled and waited for in drop.
        unsafe {
            ReadDirectoryChangesW(
                self.dir,
                self.buf.as_mut_ptr().cast(),
                (self.buf.len() * 4) as u32,
                FALSE,
                self.mask,
                ptr::null_mut(),
                &mut *self.overlapped,
                None,
            ) != 0
        }
    }

    /// The read that completed: true if a change could concern the theme. A read that failed
    /// (the folder went) or overflowed its buffer counts as one.
    fn finished(&mut self) -> bool {
        let mut n = 0u32;
        // SAFETY: the read was started on this handle with this OVERLAPPED; its event is set.
        if unsafe { GetOverlappedResult(self.dir, &*self.overlapped, &mut n, FALSE) } == 0 || n == 0 {
            return true;
        }
        let bytes = (n as usize).min(self.buf.len() * 4);
        let mut relevant = false;
        let mut off = 0usize;
        // The records: next-entry offset, action, name length in bytes, the name in UTF-16.
        while off + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= bytes {
            let base = self.buf.as_ptr().cast::<u8>();
            // Read unaligned: Windows puts each record at a DWORD boundary, Wine not always.
            // SAFETY: the record lies inside the bytes the read wrote, as the loop checks.
            let (next, len) = unsafe {
                let info = ptr::read_unaligned(base.add(off).cast::<FILE_NOTIFY_INFORMATION>());
                (info.NextEntryOffset as usize, info.FileNameLength as usize / 2)
            };
            let name_at = off + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
            if name_at + len * 2 <= bytes {
                // SAFETY: inside the bytes written, as just checked.
                let name: Vec<u16> = (0..len).map(|i| unsafe { ptr::read_unaligned(base.add(name_at + i * 2).cast::<u16>()) }).collect();
                // Windows names compare without case.
                relevant |= OsString::from_wide(&name).to_string_lossy().eq_ignore_ascii_case(&self.name.to_string_lossy());
            }
            if next == 0 {
                break;
            }
            off += next;
        }
        relevant
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut n = 0u32;
        // SAFETY: our own handles. The read under way is cancelled and waited for before the
        // buffer and the OVERLAPPED it writes go.
        unsafe {
            CancelIoEx(self.dir, &*self.overlapped);
            GetOverlappedResult(self.dir, &*self.overlapped, &mut n, TRUE);
            CloseHandle(self.dir);
            CloseHandle(self.event);
        }
    }
}

/// The watches: the folder above ours, for ours, and ours, for `colors.toml`, when it is there.
fn watches(dir: &Path) -> Vec<Watch> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else { return Vec::new() };
    Watch::new(parent, name.to_os_string(), DIR_MASK).into_iter().chain(Watch::new(dir, COLORS.into(), FILE_MASK)).collect()
}

/// Starts the thread that watches `colors.toml` in our folder below the config folder `cfg`,
/// and calls `notify` on it after the theme may have changed. False if `cfg` cannot be watched.
/// There is no Omarchy, so its state folder is not looked at.
pub(super) fn watch(cfg: PathBuf, _state: PathBuf, notify: impl Fn() + Send + 'static) -> bool {
    let dir = cfg.join(APP);
    let first = watches(&dir);
    if first.is_empty() {
        return false;
    }
    // The handles go to the thread that waits on them; they are only used there.
    struct Send_(Vec<Watch>);
    // SAFETY: kernel handles and boxed buffers, used by one thread at a time.
    unsafe impl Send for Send_ {}
    let first = Send_(first);
    thread::Builder::new()
        .name("themewatch".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut w = { first }.0;
            loop {
                if w.is_empty() {
                    // The theme is read again once the folders are watched again, as a change
                    // meanwhile went unseen.
                    thread::sleep(RETRY);
                    w = watches(&dir);
                    if !w.is_empty() {
                        notify();
                    }
                    continue;
                }
                let events: Vec<HANDLE> = w.iter().map(|w| w.event).collect();
                // SAFETY: the events are the watches' own, open while they live.
                let i = unsafe { WaitForMultipleObjects(events.len() as u32, events.as_ptr(), FALSE, INFINITE) }.wrapping_sub(WAIT_OBJECT_0) as usize;
                // A wait that failed (it should not) is a fresh start, as with no watches.
                let Some(done) = w.get_mut(i) else {
                    w = Vec::new();
                    continue;
                };
                if done.finished() {
                    // Saving a file is several changes (made, written, renamed over): reload
                    // once. Watched again from scratch, so a folder that came or went is
                    // followed.
                    thread::sleep(DEBOUNCE);
                    w = watches(&dir);
                    notify();
                } else if !done.read() {
                    w = watches(&dir);
                }
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::{env, fs};

    fn wait(rx: &mpsc::Receiver<()>, ms: u64) -> bool {
        let got = rx.recv_timeout(Duration::from_millis(ms)).is_ok();
        while rx.try_recv().is_ok() {}
        got
    }

    /// How long a change may take to be reported, generous for a loaded machine.
    const FIRES_WITHIN: u64 = 5000;

    #[test]
    fn fires_on_theme_changes() {
        let d = env::temp_dir().join(format!("kvero-themewatch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let dir = d.join(APP);
        fs::create_dir_all(&d).unwrap();
        let (tx, rx) = mpsc::channel();
        assert!(watch(d.clone(), PathBuf::new(), move || tx.send(()).unwrap()));

        // Other folders and files beside ours stay quiet.
        fs::create_dir(d.join("other")).unwrap();
        fs::write(d.join("other/colors.toml"), "x").unwrap();
        assert!(!wait(&rx, 400));

        // Our folder, made after watching started.
        fs::create_dir(&dir).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        fs::write(dir.join("settings.toml"), "").unwrap();
        assert!(!wait(&rx, 400));
        fs::write(dir.join("colors.toml"), "background = \"#000000\"\n").unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        // Written again, in place.
        fs::write(dir.join("colors.toml"), "background = \"#111111\"\n").unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        // Saved as editors save: a new file renamed over the old one, case aside.
        fs::write(dir.join("colors.toml.new"), "background = \"#222222\"\n").unwrap();
        fs::rename(dir.join("colors.toml.new"), dir.join("Colors.TOML")).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));

        // Our folder going, and coming back with a theme in it.
        fs::remove_dir_all(&dir).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        fs::create_dir(&dir).unwrap();
        assert!(wait(&rx, FIRES_WITHIN));
        fs::write(dir.join("colors.toml"), "background = \"#333333\"\n").unwrap();
        assert!(wait(&rx, FIRES_WITHIN));

        fs::remove_dir_all(&d).unwrap();
    }
}
