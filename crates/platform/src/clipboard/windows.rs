//! The clipboard on Windows: the Win32 clipboard's `CF_UNICODETEXT`, both directions. The
//! system makes `CF_TEXT` and `CF_OEMTEXT` from it for programs that ask for those.
//!
//! Lines end in `\r\n` on the clipboard, as Windows programs write and expect them (rows
//! pasted into Excel, SQL into older editors), and in `\n` alone in the app: a copy turns each
//! lone `\n` into `\r\n`, a paste each `\r\n` into `\n`. A lone `\r` is left as it is both ways.
//!
//! `CF_UNICODETEXT` ends at its first NUL, so a text with a NUL in it (a cell's value) goes
//! there with `␀` in its place, and also, exactly, in a format of the app's own, which a paste
//! in the app prefers ([`exact_format`]).
//!
//! Putting data on the clipboard needs an owner window: after `EmptyClipboard` with none,
//! `SetClipboardData` fails. This crate has no access to the app's window, and needs none: each
//! copy makes a message-only window of the system's `STATIC` class on the calling thread, which
//! owns the clipboard for that copy and is destroyed after it. The text stays: it is handed to
//! the system at once, not rendered on request, so it needs no owner to answer later.
//!
//! Other programs may render on request: `GetClipboardData` then asks the owner for the text
//! and waits for its answer. A paste reads on a thread of its own, so an owner that hangs costs
//! the UI thread [`TIMEOUT`] (as on Unix) and not the system's own wait.
//!
//! A picture goes on as `CF_DIB`, a bitmap every Windows program pastes (the system makes
//! `CF_BITMAP` from it for those that ask for that), and beside it as the PNG file in the
//! format registered as `PNG`, which office programs and browsers take first ([`png_format`]).

use std::io;
use std::ptr;
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

use super::{MAX_READ, Picture, TIMEOUT};

/// How often, and how far apart, opening the clipboard is tried: another program holding it
/// open (a clipboard manager reading what was just copied, say) makes `OpenClipboard` fail
/// until it closes it, which takes it a few milliseconds.
const OPEN_TRIES: u32 = 20;
const OPEN_PAUSE: Duration = Duration::from_millis(10);

/// The clipboard, open; closed when dropped.
struct Open;

impl Open {
    /// Opens the clipboard for `owner` (none for a read), retrying while another program has
    /// it open.
    fn new(owner: HWND) -> io::Result<Open> {
        for i in 0..OPEN_TRIES {
            // SAFETY: owner is null or a window of this thread; a successful open is closed by
            // the guard's drop.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Open);
            }
            if i + 1 < OPEN_TRIES {
                thread::sleep(OPEN_PAUSE);
            }
        }
        Err(io::Error::new(io::ErrorKind::ResourceBusy, format!("the clipboard is in use by another program: {}", io::Error::last_os_error())))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by this thread (`Open::new`).
        unsafe { CloseClipboard() };
    }
}

/// A message-only window to own the clipboard, destroyed when dropped.
struct Owner(HWND);

impl Owner {
    fn new() -> io::Result<Owner> {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: STATIC is a class the system registers for every process; the strings are
        // NUL-terminated and outlive the call. A message-only window is never shown.
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, ptr::null_mut(), ptr::null_mut(), ptr::null()) };
        if hwnd.is_null() { Err(io::Error::last_os_error()) } else { Ok(Owner(hwnd)) }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: the window was made on this thread and is destroyed once.
        unsafe { DestroyWindow(self.0) };
    }
}

/// `text` as the NUL-terminated UTF-16 the clipboard holds, with `\r\n` line ends. A NUL in
/// the text, which would end it there for every program that reads it, is written as `␀`
/// (U+2400): the rest arrives, and the place shows. The app itself reads such a text from
/// [`exact_format`] instead.
fn to_clipboard(text: &str) -> Vec<u16> {
    let mut out = Vec::with_capacity(text.len() + text.len() / 16 + 1);
    let mut prev = 0u16;
    for u in text.encode_utf16() {
        if u == u16::from(b'\n') && prev != u16::from(b'\r') {
            out.push(u16::from(b'\r'));
        }
        out.push(if u == 0 { 0x2400 } else { u });
        prev = u;
    }
    out.push(0);
    out
}

/// The clipboard's UTF-16 (up to its first NUL) as text with `\n` line ends; `None` if it is
/// not valid UTF-16.
fn from_clipboard(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16(&units[..end]).ok()?;
    Some(if text.contains("\r\n") { text.replace("\r\n", "\n") } else { text })
}

/// The clipboard format, registered by name, that holds a copied text exactly when it has a NUL
/// (which `CF_UNICODETEXT` cannot hold): its length in bytes (8, little-endian) and its UTF-8.
/// Only this app writes and reads it. `0` if it could not be registered.
fn exact_format() -> u32 {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    *FORMAT.get_or_init(|| {
        let name: Vec<u16> = "Kvero exact text\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name; the same name gives the same format in every process.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    })
}

/// `text` as [`exact_format`] holds it.
fn to_exact(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + text.len());
    out.extend_from_slice(&(text.len() as u64).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    out
}

/// The text [`exact_format`] holds; `None` if the block is not one [`to_exact`] made. The block
/// may be longer than what was written: the system rounds its size up.
fn from_exact(block: &[u8]) -> Option<String> {
    let (len, rest) = block.split_first_chunk::<8>()?;
    let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
    String::from_utf8(rest.get(..len)?.to_vec()).ok()
}

pub(super) fn copy_text(text: &str) -> io::Result<()> {
    let units = to_clipboard(text);
    let owner = Owner::new()?;
    let _open = Open::new(owner.0)?;
    // SAFETY: the clipboard is open for `owner`, so it may be emptied and written.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    put(u32::from(CF_UNICODETEXT), &bytes)?;
    if text.contains('\0') && exact_format() != 0 {
        put(exact_format(), &to_exact(text))?;
    }
    Ok(())
}

/// The clipboard format other programs register as `PNG` for a PNG file, read by office
/// programs and browsers before a bitmap. `0` if it could not be registered.
fn png_format() -> u32 {
    static FORMAT: OnceLock<u32> = OnceLock::new();
    *FORMAT.get_or_init(|| {
        let name: Vec<u16> = "PNG\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name; the same name gives the same format in every process.
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    })
}

/// The picture as `CF_DIB` holds it: a `BITMAPINFOHEADER` (40 bytes, little-endian), then the
/// rows from the bottom up, each pixel blue, green, red, each row padded to four bytes. 24 bits
/// a pixel, as the picture is opaque: a 32-bit bitmap's fourth byte is read as alpha by some
/// programs and as nothing by others.
fn to_dib(picture: &Picture) -> Vec<u8> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let stride = (w * 3).div_ceil(4) * 4;
    let mut out = Vec::with_capacity(40 + stride * h);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(picture.width as i32).to_le_bytes());
    // Positive: the rows go from the bottom up.
    out.extend_from_slice(&(picture.height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    // BI_RGB: not compressed.
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&((stride * h) as u32).to_le_bytes());
    // 96 dots an inch, in dots a metre, both ways.
    out.extend_from_slice(&3780i32.to_le_bytes());
    out.extend_from_slice(&3780i32.to_le_bytes());
    // No colour table.
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..h).rev() {
        let row = &picture.pixels[y * w..(y + 1) * w];
        for &p in row {
            out.extend_from_slice(&[p as u8, (p >> 8) as u8, (p >> 16) as u8]);
        }
        out.resize(out.len() + stride - w * 3, 0);
    }
    out
}

pub(super) fn copy_image(picture: &Picture) -> io::Result<()> {
    let dib = to_dib(picture);
    let owner = Owner::new()?;
    let _open = Open::new(owner.0)?;
    // SAFETY: the clipboard is open for `owner`, so it may be emptied and written.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    put(u32::from(CF_DIB), &dib)?;
    // The bitmap is on the clipboard, which every program pastes: the copy worked without the
    // PNG beside it, whose failure goes to the log only.
    if png_format() != 0
        && let Err(e) = put(png_format(), picture.png)
    {
        eprintln!("kvero: the picture went on the clipboard as a bitmap, but not as PNG: {e}");
    }
    Ok(())
}

/// Puts `bytes` on the clipboard, open and emptied by its owner, as `format`.
fn put(format: u32, bytes: &[u8]) -> io::Result<()> {
    // SAFETY: plain allocation; freed below unless the clipboard takes it.
    let mem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
    if mem.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: mem is a movable block of `bytes.len()` bytes, locked for the copy and unlocked
    // after.
    unsafe {
        let p = GlobalLock(mem).cast::<u8>();
        if p.is_null() {
            let e = io::Error::last_os_error();
            GlobalFree(mem);
            return Err(e);
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        GlobalUnlock(mem);
    }
    // SAFETY: the caller opened and emptied the clipboard as its owner; on success the system
    // owns mem.
    if unsafe { SetClipboardData(format, mem as HANDLE) }.is_null() {
        let e = io::Error::last_os_error();
        // SAFETY: the clipboard did not take mem, so it is still ours to free.
        unsafe { GlobalFree(mem) };
        return Err(e);
    }
    Ok(())
}

pub(super) fn read_text() -> Option<String> {
    let (tx, rx) = mpsc::channel();
    // The thread ends when the owner answers or the system gives up on it, after the paste has
    // given up already; until then it keeps the clipboard open, and the next paste finds it busy.
    thread::Builder::new()
        .name("clipboard-read".into())
        .spawn(move || {
            let _ = tx.send(read_now());
        })
        .ok()?;
    rx.recv_timeout(TIMEOUT).ok().flatten()
}

/// [`read_text`] on the calling thread, however long the owner takes: the exact text where this
/// app put one, else `CF_UNICODETEXT`.
fn read_now() -> Option<String> {
    let available = |format: u32| {
        // SAFETY: plain query.
        format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0
    };
    let (exact, text) = (available(exact_format()), available(u32::from(CF_UNICODETEXT)));
    if !exact && !text {
        return None;
    }
    // Reading needs no owner.
    let _open = Open::new(ptr::null_mut()).ok()?;
    if exact && let Some(t) = data(exact_format(), 8 + MAX_READ).as_deref().and_then(from_exact) {
        return Some(t);
    }
    // UTF-16 takes up to twice the bytes of UTF-8 for the text a paste holds.
    let bytes = data(u32::from(CF_UNICODETEXT), 2 * MAX_READ)?;
    from_clipboard(&units(&bytes))
}

/// The UTF-16 units of a `CF_UNICODETEXT` block.
fn units(bytes: &[u8]) -> Vec<u16> {
    bytes.as_chunks::<2>().0.iter().map(|&b| u16::from_le_bytes(b)).collect()
}

/// A copy of the clipboard's data in `format`, if it has some of at most `max` bytes. The
/// clipboard is open.
fn data(format: u32, max: u64) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the handle stays the clipboard's and is only read while
    // locked, below.
    let mem = unsafe { GetClipboardData(format) };
    if mem.is_null() {
        return None;
    }
    // SAFETY: as above: a global memory block the clipboard owns.
    let size = unsafe { GlobalSize(mem) };
    if size as u64 > max {
        return None;
    }
    // SAFETY: locked while it is read, `size` bytes long, unlocked after; the clipboard stays
    // open until then.
    unsafe {
        let p = GlobalLock(mem).cast::<u8>();
        if p.is_null() {
            return None;
        }
        let copy = std::slice::from_raw_parts(p, size).to_vec();
        GlobalUnlock(mem);
        Some(copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lone `\n` gets its `\r` on the way out, `\r\n` loses it on the way in; a `\r\n` already
    /// there is not doubled, a lone `\r` stays, and the text ends at the NUL.
    #[test]
    fn line_ends_both_ways() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert_eq!(to_clipboard("a\nb\r\nc\rd\n"), [wide("a\r\nb\r\nc\rd\r\n"), vec![0]].concat());
        assert_eq!(to_clipboard("a\0b"), [wide("a\u{2400}b"), vec![0]].concat(), "a NUL shows as ␀ to other programs");
        assert_eq!(from_clipboard(&wide("a\r\nb\rc\nd\0junk")).as_deref(), Some("a\nb\rc\nd"));
        assert_eq!(from_clipboard(&[0xD800, u16::from(b'x')]), None, "a lone surrogate is no text");
        assert_eq!(from_clipboard(&wide("ünï 中")).as_deref(), Some("ünï 中"));
    }

    /// The app's own format holds a text whole, NULs and all, also in a block the system made
    /// larger than asked; a block it did not write is no text.
    #[test]
    fn the_exact_format_keeps_nuls() {
        for text in ["", "a\0b", "\0\0ä中\n", "plain"] {
            assert_eq!(from_exact(&to_exact(text)).as_deref(), Some(text));
            let padded = [to_exact(text), vec![0; 7]].concat();
            assert_eq!(from_exact(&padded).as_deref(), Some(text));
        }
        assert_eq!(from_exact(&[1, 2, 3]), None);
        assert_eq!(from_exact(&[9, 0, 0, 0, 0, 0, 0, 0, b'a']), None, "shorter than it says");
        assert_eq!(from_exact(&[2, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xfe]), None, "not UTF-8");
    }

    /// A copy reads back as it was, through the system's clipboard. The test process moves to
    /// a window station of its own first, whose clipboard is its alone: the clipboard of the
    /// person at a Windows machine, which belongs to their window station, stays as it was.
    /// Run in a child process, as the window station is the whole process's.
    #[test]
    fn a_copy_reads_back() {
        if !in_own_window_station("a_copy_reads_back") {
            return;
        }
        for text in ["SELECT 1;\nSELECT 'ä中';\n", "", "one line", "a\r\nb"] {
            copy_text(text).unwrap();
            let want = text.replace("\r\n", "\n");
            assert_eq!(read_text().as_deref(), Some(want.as_str()), "{text:?}");
        }
        // The owner is gone after the copy; the text is not.
        let owner = Owner::new().unwrap();
        drop(owner);
        assert_eq!(read_text().as_deref(), Some("a\nb"));
        // A NUL comes back as it went; other programs see `␀` there, and the text after it.
        copy_text("a\0b\nc").unwrap();
        assert_eq!(read_text().as_deref(), Some("a\0b\nc"));
        {
            let _open = Open::new(ptr::null_mut()).unwrap();
            let bytes = data(u32::from(CF_UNICODETEXT), u64::MAX).unwrap();
            assert_eq!(from_clipboard(&units(&bytes)).as_deref(), Some("a\u{2400}b\nc"));
        }
        // The next copy without a NUL leaves no exact text behind.
        copy_text("x").unwrap();
        // SAFETY: plain query.
        assert_eq!(unsafe { IsClipboardFormatAvailable(exact_format()) }, 0);
    }

    /// A paste from an owner that renders on request and never answers gives up after
    /// [`TIMEOUT`], with nothing pasted: the owner here is a thread that does not take its
    /// messages.
    #[test]
    fn a_hung_owner_holds_up_a_paste_for_the_timeout_alone() {
        if !in_own_window_station("a_hung_owner_holds_up_a_paste_for_the_timeout_alone") {
            return;
        }
        let (set, hang) = mpsc::channel::<()>();
        let (go, stop) = mpsc::channel::<()>();
        thread::spawn(move || {
            let owner = Owner::new().unwrap();
            {
                let _open = Open::new(owner.0).unwrap();
                // SAFETY: the clipboard is open for `owner`; a null handle promises the text on
                // request (WM_RENDERFORMAT), which this thread never answers.
                unsafe {
                    assert!(EmptyClipboard() != 0);
                    SetClipboardData(u32::from(CF_UNICODETEXT), ptr::null_mut());
                }
            }
            set.send(()).unwrap();
            // Hangs: takes no messages until the process ends.
            let _ = stop.recv();
            drop(owner);
        });
        hang.recv().unwrap();
        let start = std::time::Instant::now();
        assert_eq!(read_text(), None);
        assert!(start.elapsed() < TIMEOUT * 3, "{:?}", start.elapsed());
        drop(go);
    }

    /// A bitmap of 2x2 pixels: the header, then the bottom row first, blue before red, each
    /// row padded from six bytes to eight.
    #[test]
    fn a_picture_as_a_bitmap() {
        let pixels = [0xff0000, 0x00ff00, 0x0000ff, 0x102030];
        let dib = to_dib(&Picture { width: 2, height: 2, pixels: &pixels, png: &[] });
        assert_eq!(dib.len(), 40 + 2 * 8);
        assert_eq!(&dib[..16], &[40, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 24, 0]);
        assert_eq!(&dib[20..24], &16u32.to_le_bytes(), "the image's size");
        assert_eq!(&dib[40..48], &[0xff, 0, 0, 0x30, 0x20, 0x10, 0, 0], "the bottom row first");
        assert_eq!(&dib[48..56], &[0, 0, 0xff, 0, 0xff, 0, 0, 0]);
    }

    /// A picture copied is on the clipboard as a bitmap and as a PNG, and replaces the text
    /// there; in a window station of its own, as for text.
    #[test]
    fn a_picture_goes_on_as_bitmap_and_png() {
        if !in_own_window_station("a_picture_goes_on_as_bitmap_and_png") {
            return;
        }
        copy_text("before").unwrap();
        let pixels = [0x112233; 6];
        let png = [0x89, b'P', b'N', b'G'];
        copy_image(&Picture { width: 3, height: 2, pixels: &pixels, png: &png }).unwrap();
        // SAFETY: plain queries.
        unsafe {
            assert_ne!(IsClipboardFormatAvailable(u32::from(CF_DIB)), 0);
            assert_ne!(IsClipboardFormatAvailable(png_format()), 0);
        }
        let _open = Open::new(ptr::null_mut()).unwrap();
        let back = data(png_format(), u64::MAX).unwrap();
        assert_eq!(&back[..4], &png, "the PNG as it went (the block may be longer)");
        let dib = data(u32::from(CF_DIB), u64::MAX).unwrap();
        assert_eq!(&dib[..8], &[40, 0, 0, 0, 3, 0, 0, 0]);
        assert!(data(u32::from(CF_UNICODETEXT), u64::MAX).is_none(), "the text is gone");
    }

    /// Whether this is the child process that runs `test` in a window station of its own; the
    /// parent starts that child, checks that it passed, and gets `false`. A child that may not
    /// make a window station skips the test rather than use the clipboard of the person at
    /// the machine, and passes.
    fn in_own_window_station(test: &str) -> bool {
        if std::env::var_os("KVERO_TEST_OWN_CLIPBOARD").is_some() {
            return own_window_station();
        }
        let exe = std::env::current_exe().unwrap();
        let st = std::process::Command::new(exe)
            .args(["--exact", &format!("clipboard::windows::tests::{test}"), "--nocapture"])
            .env("KVERO_TEST_OWN_CLIPBOARD", "1")
            .status()
            .unwrap();
        assert!(st.success(), "{test} in its own window station");
        false
    }

    /// Moves this process to a new window station, and this thread to a desktop in it; `false`
    /// where the user may not make one. On Windows 11 a user without elevation may not (access
    /// denied, whatever access is asked for); Wine allows it.
    fn own_window_station() -> bool {
        use windows_sys::Win32::System::StationsAndDesktops::{CreateDesktopW, CreateWindowStationW, SetProcessWindowStation, SetThreadDesktop};
        // Everything the clipboard and a window need on the station and its desktop.
        const ALL: u32 = 0x000F_037F;
        const DESKTOP_ALL: u32 = 0x000F_01FF;
        let name: Vec<u16> = format!("kvero-test-{}\0", std::process::id()).encode_utf16().collect();
        let desk: Vec<u16> = "Default\0".encode_utf16().collect();
        // SAFETY: NUL-terminated names that outlive the calls; the handles stay open for the
        // rest of the process, which is the test's own.
        unsafe {
            let station = CreateWindowStationW(name.as_ptr(), 0, ALL, ptr::null());
            if station.is_null() {
                let e = io::Error::last_os_error();
                assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "window station: {e}");
                eprintln!("skipped: no window station of its own for this user ({e}), and the clipboard of the desktop is not the test's to use");
                return false;
            }
            assert!(SetProcessWindowStation(station) != 0, "{}", io::Error::last_os_error());
            let desktop = CreateDesktopW(desk.as_ptr(), ptr::null(), ptr::null(), 0, DESKTOP_ALL, ptr::null());
            assert!(!desktop.is_null(), "desktop: {}", io::Error::last_os_error());
            assert!(SetThreadDesktop(desktop) != 0, "{}", io::Error::last_os_error());
        }
        true
    }
}
