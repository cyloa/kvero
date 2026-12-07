//! The system clipboard: text both directions, and a picture out. A query tool copies cells,
//! rows and SQL lists out and pastes SQL in; a chart goes out as a picture ([`copy_image`]).
//! Nothing here knows about files, and pictures are not read back.
//!
//! How a system's clipboard is reached lives in one module per system: `unix.rs` runs the
//! helper programs (`wl-copy`/`wl-paste` on Wayland, `xclip` on X11), `windows.rs` uses the
//! Win32 clipboard, and `unsupported.rs` stands in elsewhere, with no clipboard.

use std::io;
use std::time::Duration;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(not(any(unix, windows)))]
use unsupported as sys;

/// A clipboard owner that does not answer within this time is treated as empty, and a clipboard
/// tool that does not take a copy within it fails it: the UI thread waits for a paste and for a
/// copy.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
const TIMEOUT: Duration = Duration::from_secs(1);
/// Larger clipboard contents are ignored rather than read into memory: a paste into the editor
/// is SQL, not a dump.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
const MAX_READ: u64 = 16 << 20;

/// Puts `text` on the system clipboard of the running session, as plain text.
pub fn copy_text(text: &str) -> io::Result<()> {
    sys::copy_text(text)
}

/// A picture for the clipboard: its pixels and the same picture as a PNG file, made by the
/// caller (the pixels' crate has the encoder). Each system takes the form its programs read:
/// the PNG on Wayland and X11, both on Windows.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    pub width: u32,
    pub height: u32,
    /// Row after row from the top, a pixel as `0x00RRGGBB`, opaque.
    pub pixels: &'a [u32],
    pub png: &'a [u8],
}

/// Puts `picture` on the system clipboard of the running session, in place of what was there:
/// as `image/png` through `wl-copy` or `xclip`, and on Windows as a device-independent bitmap
/// (`CF_DIB`, which every Windows program pastes) beside the registered `PNG` format (which
/// office programs and browsers prefer). The error says why it could not, as for text.
pub fn copy_image(picture: &Picture) -> io::Result<()> {
    if picture.pixels.len() < picture.width as usize * picture.height as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the picture has fewer pixels than its size"));
    }
    sys::copy_image(picture)
}

/// The text on the system clipboard, for a paste (on Windows with its lines ending in `\n`
/// alone, as everywhere else). `None`
/// without a clipboard, when it holds no text, when its owner does not answer in time, when it
/// is larger than 16 MiB, or when it is not valid Unicode (lossily decoded instead would put
/// replacement characters into SQL).
pub fn read_text() -> Option<String> {
    sys::read_text()
}
