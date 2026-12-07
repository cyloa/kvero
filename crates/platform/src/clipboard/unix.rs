//! The clipboard on Linux and the other Unixes, through helper programs: `wl-copy`/`wl-paste`
//! on Wayland and `xclip` on X11. Without a Wayland or X11 display
//! there is no clipboard. A picture goes as `image/png`, which both tools offer under that
//! type alone.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::{MAX_READ, Picture, TIMEOUT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Wayland,
    X11,
}

fn backend() -> Option<Backend> {
    let set = |v: &str| std::env::var_os(v).is_some_and(|s| !s.is_empty());
    if set("WAYLAND_DISPLAY") {
        Some(Backend::Wayland)
    } else if set("DISPLAY") {
        Some(Backend::X11)
    } else {
        None
    }
}

/// Waits for `child` on a small thread of its own, so it does not stay a zombie and the caller
/// does not block on a helper that stays on to serve the selection.
fn reap(mut child: Child) {
    let _ = thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        let _ = child.wait();
    });
}

/// Runs a clipboard reader and returns its stdout: `None` after `timeout`, if the output
/// reaches `max` bytes, or if the helper fails.
fn capture_for(prog: &str, args: &[&str], timeout: Duration, max: u64) -> Option<Vec<u8>> {
    let mut child = Command::new(prog).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        let mut buf = Vec::new();
        let res = (&mut out).take(max).read_to_end(&mut buf);
        let _ = tx.send(res.map(|_| buf));
    });
    let deadline = Instant::now() + timeout;
    let res = reader.ok().and_then(|_| rx.recv_timeout(timeout).ok());
    let buf = match res {
        Some(Ok(buf)) if (buf.len() as u64) < max => buf,
        _ => {
            let _ = child.kill();
            reap(child);
            return None;
        }
    };
    // A helper may close its output and stay on: the deadline covers its exit too.
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success().then_some(buf),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                reap(child);
                return None;
            }
        }
    }
}

/// Puts `text` on the clipboard of the running session, as plain text (the tools' default
/// targets, which X11 apps ask for as `UTF8_STRING`).
pub(super) fn copy_text(text: &str) -> io::Result<()> {
    let (prog, args): (&str, &[&str]) = match backend() {
        Some(Backend::Wayland) => ("wl-copy", &[]),
        Some(Backend::X11) => ("xclip", &["-selection", "clipboard", "-i"]),
        None => return Err(io::Error::new(io::ErrorKind::NotFound, "no Wayland or X11 display")),
    };
    feed(prog, args, text.as_bytes(), TIMEOUT)
}

/// Puts the picture's PNG on the clipboard as `image/png`.
pub(super) fn copy_image(picture: &Picture) -> io::Result<()> {
    let (prog, args): (&str, &[&str]) = match backend() {
        Some(Backend::Wayland) => ("wl-copy", &["--type", "image/png"]),
        Some(Backend::X11) => ("xclip", &["-selection", "clipboard", "-t", "image/png", "-i"]),
        None => return Err(io::Error::new(io::ErrorKind::NotFound, "no Wayland or X11 display")),
    };
    feed(prog, args, picture.png, TIMEOUT)
}

/// Runs the clipboard tool `prog` with `args` and gives it `bytes` on its stdin, written on a
/// thread of its own and waited for until `timeout`. Both tools connect to their display before
/// they read: one whose display does not answer would hold the caller (the window's thread)
/// for good once the bytes are more than the pipe holds (64 KiB, less than a picture). Past
/// the deadline the tool is stopped and the copy fails with [`io::ErrorKind::TimedOut`].
fn feed(prog: &str, args: &[&str], bytes: &[u8], timeout: Duration) -> io::Result<()> {
    // The error names the tool, so the notice tells what to install.
    let mut child = Command::new(prog).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => io::Error::new(e.kind(), format!("{prog} is not installed")),
        _ => io::Error::new(e.kind(), format!("{prog}: {e}")),
    })?;
    let Some(mut stdin) = child.stdin.take() else {
        reap(child);
        return Ok(());
    };
    let (tx, rx) = mpsc::channel();
    let bytes = bytes.to_vec();
    // Both tools read stdin to EOF, then fork into the background to serve the selection: the
    // pipe is closed once written.
    let writer = thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        let res = stdin.write_all(&bytes);
        drop(stdin);
        let _ = tx.send(res);
    });
    let res = match writer.map(|_| rx.recv_timeout(timeout)) {
        Err(e) => Err(e),
        Ok(Ok(res)) => res,
        Ok(Err(_)) => {
            // Stopped, the tool closes its end of the pipe, and the write ends with it.
            let _ = child.kill();
            Err(io::Error::new(io::ErrorKind::TimedOut, format!("{prog} did not read it within {timeout:?}")))
        }
    };
    reap(child);
    res
}

/// The text on the clipboard: `None` without a display or a tool, when the clipboard holds no
/// text, when its owner does not answer in time, or when it is not UTF-8.
pub(super) fn read_text() -> Option<String> {
    let (prog, args): (&str, &[&str]) = match backend()? {
        Backend::Wayland => ("wl-paste", &["--no-newline", "--type", "text"]),
        Backend::X11 => ("xclip", &["-selection", "clipboard", "-o"]),
    };
    String::from_utf8(capture_for(prog, args, TIMEOUT, MAX_READ)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A helper that closes its output but stays on is given up on at the deadline too.
    #[test]
    fn capture_gives_up_on_a_helper_that_lingers() {
        let start = Instant::now();
        assert_eq!(capture_for("sh", &["-c", "printf x; exec >&-; sleep 2"], Duration::from_millis(100), 64), None);
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        assert_eq!(capture_for("sh", &["-c", "printf x"], Duration::from_secs(2), 64), Some(b"x".to_vec()));
    }

    /// A copy hands its bytes to the tool whole, a picture's binary as it is (a stand-in for
    /// `wl-copy` that writes them to a file: the clipboard of this desktop is not the test's);
    /// a tool that is not there is named in the error.
    #[test]
    fn a_copy_feeds_the_tool() {
        let dir = std::env::temp_dir().join(format!("kvero-clipboard-feed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("fed");
        let bytes: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
        feed("sh", &["-c", "cat > \"$0.part\" && mv \"$0.part\" \"$0\"", out.to_str().unwrap()], &bytes, Duration::from_secs(5)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !out.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(std::fs::read(&out).unwrap(), bytes);
        std::fs::remove_dir_all(&dir).unwrap();
        let e = feed("/nonexistent/wl-copy", &[], b"x", TIMEOUT).unwrap_err();
        assert!(e.to_string().contains("is not installed"), "{e}");
    }

    /// A tool that connects to its display before it reads its input (wl-copy, xclip), its
    /// display not answering: a text that fits the pipe is handed over at once, a picture
    /// larger than the pipe's 64 KiB is given up on at the deadline, the tool stopped and the
    /// copy said to have failed, instead of holding the caller (the window's thread) for good.
    #[test]
    fn a_copy_gives_up_on_a_tool_that_does_not_read() {
        let slow = ["-c", "sleep 5; cat > /dev/null"];
        let deadline = Duration::from_millis(200);
        let start = Instant::now();
        feed("sh", &slow, &[b'x'; 10_000], deadline).unwrap();
        assert!(start.elapsed() < Duration::from_secs(1), "a text waited {:?}", start.elapsed());
        let start = Instant::now();
        let e = feed("sh", &slow, &vec![0u8; 650_000], deadline).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(e.to_string().starts_with("sh did not read"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(3), "a picture waited {:?}", start.elapsed());
    }

    /// Output that reaches the limit is dropped whole rather than cut, and a failing helper
    /// gives nothing.
    #[test]
    fn capture_limits_and_failures() {
        assert_eq!(capture_for("sh", &["-c", "printf 0123456789"], Duration::from_secs(2), 10), None);
        assert_eq!(capture_for("sh", &["-c", "printf 012345678"], Duration::from_secs(2), 10), Some(b"012345678".to_vec()));
        assert_eq!(capture_for("sh", &["-c", "printf x; exit 1"], Duration::from_secs(2), 64), None);
        assert_eq!(capture_for("/nonexistent/helper", &[], Duration::from_secs(2), 64), None);
    }
}
