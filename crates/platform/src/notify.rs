//! Desktop notifications: one line that a request waits in the app, when its window is not in
//! front. Through `notify-send`, which every desktop with a notification daemon understands; a
//! system without it just shows none. Windows shows none yet ([`desktop`] says why).

#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

/// Shows `title` and `body` as a notification of Kvero, without waiting for it. The texts
/// go to `notify-send` as arguments, never through a shell.
#[cfg(target_os = "linux")]
pub fn desktop(title: &str, body: &str) {
    let spawned = Command::new("notify-send")
        .args(["--app-name=Kvero", "--icon=kvero", "--", title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    // Reaped on a thread of its own, so it leaves no zombie behind.
    if let Ok(mut child) = spawned {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Where no port provides notifications yet, none is shown.
///
/// On Windows a toast needs an AppUserModelID that is registered (by the installer's Start
/// menu shortcut, or under `HKCU\Software\Classes\AppUserModelId`) and the WinRT toast API,
/// which `windows-sys` does not have; a toast from a program that has neither is dropped. So
/// it waits for an installer. Until then a flashing taskbar button (winit's
/// `request_user_attention`, `FlashWindowEx` underneath) is the way for the window to ask for
/// attention, which is the app's to do.
#[cfg(not(target_os = "linux"))]
pub fn desktop(_title: &str, _body: &str) {}
