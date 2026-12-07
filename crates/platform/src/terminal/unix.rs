//! The terminal on Unix, through its settings (termios). A program always has its terminal
//! here, so there is no console to borrow.
//!
//! A hidden answer is read with the terminal's own line editing (canonical mode) off as well as
//! its echo, a byte at a time. In that mode Linux keeps at most 4,095 bytes of a line and macOS
//! 1,024, and drops the rest without a word: an Entra ID access token pasted at the prompt can
//! be longer, and would fail to sign in for no reason anyone could see. The editing a hidden
//! answer needs is done here instead ([`edit`]), and the keys that would send a signal are read
//! as keys, so the settings are put back however the prompt ends.

use std::io::{self, Read};
use std::os::fd::RawFd;

use zeroize::{Zeroize, Zeroizing};

/// Unbuffered reader over a raw file descriptor so hidden input never passes through
/// `std::io::stdin()`'s global `BufReader` (which would leave secrets unzeroized in memory and
/// over-read past the line break).
struct FdReader(RawFd);

impl Read for FdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is valid for `buf.len()` writable bytes for the duration of the syscall.
        let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
    }
}

/// Reads one line from the terminal on stdin without showing it (see the module).
pub(super) fn read_hidden() -> io::Result<String> {
    read_hidden_from(0, &mut FdReader(0))
}

/// [`read_hidden`] from the terminal `fd`, whose bytes come through `input`. Refuses to read
/// if the terminal's settings cannot be changed to hide echo.
fn read_hidden_from(fd: RawFd, input: &mut impl Read) -> io::Result<String> {
    let raw = Raw::new(fd)?;
    let line = edit(input, &raw.keys);
    drop(raw);
    let mut line = line?;
    String::from_utf8(std::mem::take(&mut *line)).map_err(|e| {
        e.into_bytes().zeroize();
        io::Error::new(io::ErrorKind::InvalidData, "the answer is not UTF-8")
    })
}

/// The keys that edit a hidden answer, as the terminal's settings name them; 0 is a key the
/// settings turned off.
#[derive(Clone, Copy, Debug)]
struct Keys {
    /// Takes back the last character (Backspace).
    erase: u8,
    /// Takes back the whole line (Ctrl+U).
    kill: u8,
    /// Gives up (Ctrl+C, Ctrl+\).
    intr: u8,
    quit: u8,
    /// Gives up on an empty line (Ctrl+D).
    eof: u8,
    /// Would stop the program (Ctrl+Z): left out, as no answer holds it.
    susp: u8,
}

impl Keys {
    /// The keys of most terminals.
    #[cfg(test)]
    const USUAL: Keys = Keys { erase: 0x7f, kill: 0x15, intr: 0x03, quit: 0x1c, eof: 0x04, susp: 0x1a };
}

/// Value of a disabled `termios.c_cc` control key (`0` on Linux, `0xff` on macOS/BSD).
const VDISABLE: libc::cc_t = libc::_POSIX_VDISABLE;

/// Whether byte `b` is `key`, a key the settings did not turn off.
fn is(key: u8, b: u8) -> bool {
    key != VDISABLE && key == b
}

/// Reads an answer from `input`, a terminal without line editing, up to Enter (`\r` or `\n`).
/// The erase key (or DEL or Ctrl+H, which Backspace sends on one terminal or another) takes back
/// the last character, the kill key the whole line; the interrupt and quit keys give up, and so
/// do the end-of-file key and the end of the input on an empty line. Every other byte is the
/// answer's, as typed or pasted, however many. What is let go of is wiped.
fn edit(input: &mut impl Read, keys: &Keys) -> io::Result<Zeroizing<Vec<u8>>> {
    let gave_up = || io::Error::other("the prompt was given up");
    let mut line = Zeroizing::new(Vec::with_capacity(4096));
    let mut byte = [0u8; 1];
    loop {
        let b = match input.read(&mut byte) {
            Ok(0) if line.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(0) => return Ok(line),
            Ok(_) => byte[0],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        byte[0] = 0;
        match b {
            b'\r' | b'\n' => return Ok(line),
            _ if is(keys.intr, b) || is(keys.quit, b) => return Err(gave_up()),
            _ if is(keys.eof, b) && line.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
            _ if is(keys.eof, b) || is(keys.susp, b) => {}
            _ if is(keys.kill, b) => line.clear(),
            _ if is(keys.erase, b) || b == 0x7f || b == 0x08 => {
                // A character's continuation bytes, then its first.
                while line.last().is_some_and(|c| c & 0xc0 == 0x80) {
                    line.pop();
                }
                line.pop();
            }
            _ => {
                if line.len() == line.capacity() {
                    // Grown into memory of its own, so that the old is wiped as it goes.
                    let mut more = Zeroizing::new(Vec::with_capacity(line.capacity() * 2));
                    more.extend_from_slice(&line);
                    line = more;
                }
                line.push(b);
            }
        }
    }
}

/// The terminal `fd` without echo, line editing or signals from keys, a byte at a time, for as
/// long as this lives; its settings before are put back when it drops.
struct Raw {
    fd: RawFd,
    saved: libc::termios,
    keys: Keys,
}

/// Calls `f` until it succeeds or fails with an error other than `EINTR`.
fn retry_eintr(mut f: impl FnMut() -> libc::c_int) -> io::Result<()> {
    loop {
        if f() == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

impl Raw {
    /// Turns off echo, canonical line editing, and signal keys on `fd`; fails instead of
    /// reading with echo on if the settings cannot be applied.
    fn new(fd: RawFd) -> io::Result<Raw> {
        // SAFETY: tcgetattr fills a plain struct for `fd`, and tcsetattr reads one.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            retry_eintr(|| libc::tcgetattr(fd, &mut t))?;
            let saved = t;
            t.c_iflag &= !(libc::ICRNL | libc::IGNCR);
            t.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
            t.c_cc[libc::VMIN] = 1;
            t.c_cc[libc::VTIME] = 0;
            retry_eintr(|| libc::tcsetattr(fd, libc::TCSANOW, &t))?;
            // POSIX allows tcsetattr to return 0 on partial application: verify echo and
            // canonical mode are actually off.
            let mut applied: libc::termios = std::mem::zeroed();
            let verified = retry_eintr(|| libc::tcgetattr(fd, &mut applied)).is_ok() && applied.c_lflag & (libc::ECHO | libc::ICANON) == 0;
            if !verified {
                let _ = retry_eintr(|| libc::tcsetattr(fd, libc::TCSANOW, &saved));
                return Err(io::Error::new(io::ErrorKind::Unsupported, "could not turn terminal echo off"));
            }
            let key = |i: usize| saved.c_cc[i];
            let keys = Keys {
                erase: key(libc::VERASE),
                kill: key(libc::VKILL),
                intr: key(libc::VINTR),
                quit: key(libc::VQUIT),
                eof: key(libc::VEOF),
                susp: key(libc::VSUSP),
            };
            Ok(Raw { fd, saved, keys })
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: puts back the settings read in `new` for the same fd.
        let _ = retry_eintr(|| unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved) });
    }
}

pub(super) fn use_parent_console() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(bytes: &[u8]) -> io::Result<String> {
        edit(&mut &bytes[..], &Keys::USUAL).map(|l| String::from_utf8(l.to_vec()).unwrap())
    }

    /// Backspace takes back a character, also one of several bytes; Ctrl+U the line; Ctrl+D
    /// only gives up on an empty line, and Ctrl+Z is left out. Enter is `\r` or `\n`.
    #[test]
    fn keys_edit_the_answer() {
        assert_eq!(typed(b"abc\x7fd\r").unwrap(), "abd");
        assert_eq!(typed("aä\x08\x7fb\n".as_bytes()).unwrap(), "b");
        assert_eq!(typed(b"\x7f\x7fx\n").unwrap(), "x");
        assert_eq!(typed(b"wrong\x15right\r").unwrap(), "right");
        assert_eq!(typed(b"ab\x04c\x1a\n").unwrap(), "abc");
        assert_eq!(typed(b"the end").unwrap(), "the end", "the input ended");
        assert_eq!(typed(b"\r").unwrap(), "");
    }

    /// Ctrl+C and Ctrl+\ give up, and so do Ctrl+D and the end of the input on an empty line.
    #[test]
    fn keys_give_up() {
        for bytes in [&b"ab\x03cd\n"[..], b"\x1c", b"\x04", b""] {
            assert!(typed(bytes).is_err(), "{bytes:?}");
        }
    }

    /// A key the settings turned off (`_POSIX_VDISABLE`) is no key: that byte is part of the
    /// answer.
    #[test]
    fn keys_turned_off_are_bytes() {
        let keys = Keys { kill: VDISABLE, ..Keys::USUAL };
        let input = [b'a', VDISABLE, b'b', b'\n'];
        assert_eq!(&edit(&mut &input[..], &keys).unwrap()[..], &[b'a', VDISABLE, b'b']);
    }

    /// An answer of any length comes whole.
    #[test]
    fn long_answers_come_whole() {
        let token = "x".repeat(20_000);
        assert_eq!(typed(format!("{token}\r").as_bytes()).unwrap(), token);
    }

    /// On a real terminal (a pseudo-terminal): a token pasted at once, longer than the 4,095
    /// bytes Linux keeps of a line in canonical mode, comes whole; Ctrl+C gives up; and the
    /// terminal's settings are what they were afterwards, either way.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_paste_on_a_terminal_comes_whole() {
        use std::fs::File;
        use std::io::Write;
        use std::os::fd::{AsRawFd, FromRawFd};

        let (mut master, slave) = {
            let (mut m, mut s) = (0, 0);
            // SAFETY: openpty writes two descriptors, which the files take over; no name, no
            // settings or size of our own.
            unsafe {
                assert_eq!(libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()), 0);
                (File::from_raw_fd(m), File::from_raw_fd(s))
            }
        };
        let fd = slave.as_raw_fd();
        let settings = || {
            // SAFETY: reads the settings of the pseudo-terminal this test holds open.
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(fd, &mut t), 0);
                (t.c_lflag, t.c_cc[libc::VMIN], t.c_cc[libc::VTIME])
            }
        };
        let before = settings();
        assert_ne!(before.0 & libc::ICANON, 0, "a new terminal edits lines");
        let mut input = FdReader(fd);
        let token = "eyJ0".repeat(2_000);
        for (pasted, want) in [(format!("{token}\r"), Some(token.clone())), ("abc\x03".to_string(), None)] {
            let writer = std::thread::scope(|scope| {
                // The paste comes once the prompt reads it, as a person pastes into the prompt.
                let w = scope.spawn(|| {
                    while settings().0 & libc::ICANON != 0 {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    master.write_all(pasted.as_bytes())
                });
                let got = read_hidden_from(fd, &mut input);
                (w.join().unwrap(), got)
            });
            writer.0.unwrap();
            match want {
                Some(want) => assert_eq!(writer.1.unwrap(), want),
                None => assert!(writer.1.is_err()),
            }
            assert_eq!(settings(), before);
        }
        // Two answers sent back-to-back are not over-read past the first line break.
        let both = std::thread::scope(|scope| {
            let w = scope.spawn(|| {
                while settings().0 & libc::ICANON != 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                master.write_all(b"first\nsecond\n")
            });
            let first = read_hidden_from(fd, &mut input).unwrap();
            let second = read_hidden_from(fd, &mut input).unwrap();
            (w.join().unwrap(), first, second)
        });
        both.0.unwrap();
        assert_eq!((both.1.as_str(), both.2.as_str()), ("first", "second"));
        // A non-terminal fd refuses to read rather than falling back to echoed input.
        assert!(read_hidden_from(-1, &mut &b"secret\n"[..]).is_err());
    }
}
