//! The file dialog on Windows: the common item dialog (`IFileOpenDialog`, `IFileSaveDialog`),
//! on a thread of its own with a COM apartment of its own, as `Show` returns only once the
//! dialog closes. Over an owner window it is modal: Windows gives that window no input until
//! the dialog closes, while the window goes on drawing.
//!
//! Only the dialog's thread may call into the dialog, and it is inside `Show`. So a dialog that
//! is no longer wanted is closed by a timer of that thread, which `Show`'s message loop runs.

use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use windows::core::{HRESULT, PCWSTR};

use super::{ALL_FILES, Answer, Owner, Purpose, Request};

/// How often the dialog's thread looks whether the dialog is still wanted.
const LOOKS_EVERY_MS: u32 = 200;

/// Dropping it closes the dialog.
pub(super) struct Dialog(Arc<AtomicBool>);

impl Drop for Dialog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) fn available() -> bool {
    true
}

pub(super) fn open(request: Request, answer: Box<dyn FnOnce(Answer) + Send>) -> Result<Dialog, String> {
    let unwanted = Arc::new(AtomicBool::new(false));
    let seen = unwanted.clone();
    // The shell's extensions run on this thread, so it gets the usual stack.
    let started = std::thread::Builder::new().name("file-dialog".into()).spawn(move || {
        // SAFETY: the thread is new, so it has no apartment yet; it leaves the one it made.
        let made = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let came = show(&request, &seen).unwrap_or_else(|e| match e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
            true => Answer::Cancelled,
            false => Answer::Failed(format!("The system's file dialog could not be shown: {}.", e.message().trim_end_matches('.'))),
        });
        if made {
            // SAFETY: everything the apartment made was let go of in `show`.
            unsafe { CoUninitialize() };
        }
        answer(came);
    });
    started.map_err(|e| format!("The system's file dialog could not be started: {e}."))?;
    Ok(Dialog(unwanted))
}

pub(super) fn run_helper(_args: &[String]) {}

/// A NUL-terminated UTF-16 copy of `s`, for the calls that take one.
fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().filter(|&u| u != 0).chain([0]).collect()
}

thread_local! {
    /// The dialog this thread shows, and whether it is no longer wanted: for the timer, which
    /// is told nothing.
    static SHOWN: RefCell<Option<(IFileDialog, Arc<AtomicBool>)>> = const { RefCell::new(None) };
}

/// Closes the dialog once nobody wants it. It then ends as a cancelled one.
unsafe extern "system" fn look(_: HWND, _: u32, _: usize, _: u32) {
    let shown = SHOWN.with_borrow(|s| s.clone());
    if let Some((dialog, unwanted)) = shown
        && unwanted.load(Ordering::Acquire)
    {
        // SAFETY: this is the dialog's own thread, inside its `Show`.
        let _ = unsafe { dialog.Close(HRESULT::from_win32(ERROR_CANCELLED.0)) };
    }
}

fn show(r: &Request, unwanted: &Arc<AtomicBool>) -> windows::core::Result<Answer> {
    // SAFETY: COM is set up on this thread. Every string passed is NUL-terminated and lives
    // until the call returned, and the dialog keeps copies.
    unsafe {
        let class = if r.purpose == Purpose::Save { &FileSaveDialog } else { &FileOpenDialog };
        let dialog: IFileDialog = CoCreateInstance(class, None, CLSCTX_INPROC_SERVER)?;
        // Files only, not a library's or a phone's items, and this process keeps its folder.
        let more = match r.purpose {
            Purpose::Open => FOS_FILEMUSTEXIST,
            Purpose::Save => FOS_OVERWRITEPROMPT,
            Purpose::Folder => FOS_PICKFOLDERS,
        };
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST | more)?;
        dialog.SetTitle(PCWSTR(wide(&r.title).as_ptr()))?;
        if r.purpose != Purpose::Folder && !r.types.is_empty() {
            let mut types: Vec<(Vec<u16>, Vec<u16>)> =
                r.types.iter().map(|t| (wide(&t.name), wide(t.extensions.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";")))).collect();
            types.push((wide(ALL_FILES), wide("*.*")));
            let specs: Vec<COMDLG_FILTERSPEC> =
                types.iter().map(|(name, spec)| COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }).collect();
            dialog.SetFileTypes(&specs)?;
            // What a name typed without an extension gets, before the dialog asks whether to
            // replace the file.
            if let Some(e) = r.types[0].extensions.first() {
                dialog.SetDefaultExtension(PCWSTR(wide(e).as_ptr()))?;
            }
        }
        if let Some(folder) = r.folder.as_ref().filter(|f| f.is_dir()) {
            // The shell parses `\` only. A folder it does not know leaves the start to it.
            let folder = wide(folder.to_string_lossy().replace('/', "\\"));
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder.as_ptr()), None) {
                let _ = dialog.SetFolder(&item);
            }
        }
        if r.purpose == Purpose::Save && !r.name.is_empty() {
            dialog.SetFileName(PCWSTR(wide(&r.name).as_ptr()))?;
        }
        let owner = match r.owner {
            Some(Owner::Win32(hwnd)) => Some(HWND(hwnd as *mut _)),
            _ => None,
        };
        SHOWN.set(Some((dialog.clone(), unwanted.clone())));
        let timer = SetTimer(None, 0, LOOKS_EVERY_MS, Some(look));
        let shown = dialog.Show(owner);
        let _ = KillTimer(None, timer);
        SHOWN.set(None);
        shown?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Answer::Chosen(PathBuf::from(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A dialog nobody wants any more closes, as a cancelled one.
    #[test]
    #[ignore = "shows a dialog for a moment: run it under Wine, or where nobody works"]
    fn a_dropped_dialog_closes() {
        for purpose in [Purpose::Open, Purpose::Save, Purpose::Folder] {
            let (tx, rx) = mpsc::channel();
            let types = vec![crate::picker::FileType::new("SQL files", &["sql"])];
            let folder = Some(std::env::temp_dir());
            let r = Request { purpose, title: "Open".into(), folder, name: "x.sql".into(), types, owner: None };
            let dialog = open(r, Box::new(move |a| tx.send(a).unwrap())).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)), Err(mpsc::RecvTimeoutError::Timeout), "it stays open");
            drop(dialog);
            assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), Answer::Cancelled, "{purpose:?}");
        }
    }
}
