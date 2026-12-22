//! The system's own dialog for choosing a file or a folder. The app asks for one with
//! [`open`] and goes on: the dialog lives on a thread (and on Linux in a process) of its own,
//! may stay open for hours, and what the user chose comes through a callback. Dropping the
//! [`Dialog`] closes it.
//!
//! How a system shows it lives in one module per system: `linux.rs` asks the desktop portal
//! (`org.freedesktop.portal.FileChooser`), `windows.rs` uses the common item dialog, and
//! `unsupported.rs` stands in elsewhere, with no dialog: there [`available`] says so, and a
//! path is typed.

use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "linux", windows)))]
use unsupported as sys;

/// What is chosen in the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// A file that is there.
    Open,
    /// The name and folder a file is written to. The dialog asks before it gives the path of a
    /// file that is there already.
    Save,
    /// A folder that is there.
    Folder,
}

/// A kind of file the dialog can be narrowed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileType {
    /// As the dialog names it ("SQL files").
    pub name: String,
    /// The extensions of such files, in lower case and without the dot.
    pub extensions: Vec<String>,
}

impl FileType {
    pub fn new(name: &str, extensions: &[&str]) -> FileType {
        FileType { name: name.into(), extensions: extensions.iter().map(|e| e.to_string()).collect() }
    }
}

/// What the entry that shows every file is called.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
const ALL_FILES: &str = "All files";

/// The app's window, as far as a dialog can be put over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A window's X11 id.
    X11(u32),
    /// A window's `HWND`.
    Win32(isize),
}

/// The dialog wanted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub purpose: Purpose,
    /// The dialog's title.
    pub title: String,
    /// The folder it starts in; without one, or where the folder is not there, the system
    /// chooses.
    pub folder: Option<PathBuf>,
    /// The name proposed for a file to save.
    pub name: String,
    /// The kinds of file offered, the first one set. "All files" always comes after them.
    pub types: Vec<FileType>,
    /// The window the dialog belongs to. Without it the dialog is a window of its own, which
    /// can end up behind the app's.
    pub owner: Option<Owner>,
}

/// What a dialog came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Chosen(PathBuf),
    /// Closed without a choice.
    Cancelled,
    /// This system has no such dialog; it only turned out on asking.
    NoDialog,
    /// It could not be shown, or ended without an answer: why, as a sentence.
    Failed(String),
}

/// A dialog that is open. Dropping it closes the dialog; its answer may still come then, and is
/// for nobody.
pub struct Dialog(#[allow(dead_code)] sys::Dialog);

/// Whether this system has a dialog to ask for, as far as that can be told without asking.
pub fn available() -> bool {
    sys::available()
}

/// Shows the dialog and returns at once. `answer` is called once, on another thread, when the
/// user chose or closed it. The error, a sentence, is why there is no dialog.
pub fn open(request: Request, answer: impl FnOnce(Answer) + Send + 'static) -> Result<Dialog, String> {
    sys::open(request, Box::new(answer)).map(Dialog)
}

/// For the program's `main`, before it does anything else: on Linux the dialog is asked for by
/// a second process of the same program (see `linux.rs`), and this is that process's whole
/// life when `args` (without the program's name) say it is one; it then does not return.
pub fn run_helper(args: &[String]) {
    sys::run_helper(args);
}
