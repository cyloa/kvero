//! The file dialog on Linux: the desktop portal's (`linux/portal.rs`), asked for by a second
//! process of the same program.
//!
//! The second process is there because the portal looks its caller up in `/proc/<pid>/root`, to
//! tell a sandboxed program from one of the system, and refuses a caller it cannot look at.
//! This program marks itself as not dumpable, for the rows and passwords in its memory
//! ([`crate::process::set_non_dumpable`]), and that closes `/proc/<pid>` to every other process:
//! asked from here, the portal answers "Unable to open /proc/<pid>/root". The mark does not
//! outlive starting a program, so the helper can be looked at, and it knows nothing but the
//! request. It is this program's own file (`/proc/self/exe`, which is still this version after
//! an update replaced the file) with [`HELPER`] as its only argument; [`run_helper`] is its
//! whole life.
//!
//! The request goes to its standard input, the answer comes on its standard output. Its input
//! stays open for as long as the dialog is wanted: the helper closes the dialog and ends when
//! the input ends, which happens when the [`Dialog`] is dropped and also when this process ends
//! in any way.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};

use super::{Answer, FileType, Owner, Purpose, Request};

mod portal;

/// The argument that makes the program the helper. For [`open`] alone; it is not in the usage.
const HELPER: &str = "--file-dialog-helper";

/// Said when the helper ended without an answer.
const ENDED: &str = "The system's file dialog ended without an answer.";

/// The helper's input: closing it closes the dialog.
pub(super) struct Dialog(#[allow(dead_code)] ChildStdin);

/// Whether there is a session bus to ask on. Whether a portal answers there is only known once
/// it is asked, which may have to start it: not something to do before a dialog is wanted.
pub(super) fn available() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|a| !a.is_empty())
        || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| Path::new(&dir).join("bus").exists())
}

pub(super) fn open(request: Request, answer: Box<dyn FnOnce(Answer) + Send>) -> Result<Dialog, String> {
    let why = |e: std::io::Error| format!("The system's file dialog could not be started: {e}.");
    let mut helper = Command::new("/proc/self/exe").arg0("kvero").arg(HELPER).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(why)?;
    let (Some(mut input), Some(mut output)) = (helper.stdin.take(), helper.stdout.take()) else { return Err(ENDED.into()) };
    // Far less than a pipe holds, so this does not wait for the helper.
    let sent = input.write_all(&encode_request(&request));
    let waits = std::thread::Builder::new().name("file-dialog".into()).stack_size(128 * 1024).spawn(move || {
        let mut said = Vec::new();
        let read = output.read_to_end(&mut said);
        let _ = helper.wait();
        answer(read.ok().and_then(|_| decode_answer(&said)).unwrap_or_else(|| Answer::Failed(ENDED.into())));
    });
    waits.map_err(why)?;
    sent.map_err(why)?;
    Ok(Dialog(input))
}

pub(super) fn run_helper(args: &[String]) {
    if args != [HELPER] {
        return;
    }
    let mut input = std::io::stdin();
    if let Some(request) = read_request(&mut input)
        && let Some(answer) = portal::choose(&request, input.as_raw_fd())
    {
        // The app is gone when this fails.
        let _ = std::io::stdout().write_all(&encode_answer(&answer));
    }
    std::process::exit(0);
}

/// Appends `bytes` as the two processes send them: their number, then themselves.
fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Takes what [`put`] appended off the front of `rest`; `None` when it is cut short.
fn take<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, after) = rest.split_first_chunk::<4>()?;
    let (bytes, after) = after.split_at_checked(u32::from_le_bytes(*len) as usize)?;
    *rest = after;
    Some(bytes)
}

fn take_text(rest: &mut &[u8]) -> Option<String> {
    String::from_utf8(take(rest)?.to_vec()).ok()
}

/// The request as one block for [`put`], so the helper knows where it ends while its input
/// stays open.
fn encode_request(r: &Request) -> Vec<u8> {
    let mut body = Vec::new();
    let purpose = match r.purpose {
        Purpose::Open => b'o',
        Purpose::Save => b's',
        Purpose::Folder => b'f',
    };
    put(&mut body, &[purpose]);
    put(&mut body, r.title.as_bytes());
    put(&mut body, r.folder.as_deref().map_or(&[], |f| f.as_os_str().as_bytes()));
    put(&mut body, r.name.as_bytes());
    let owner = match r.owner {
        Some(Owner::X11(id)) => format!("x11:{id:x}"),
        _ => String::new(),
    };
    put(&mut body, owner.as_bytes());
    for t in &r.types {
        put(&mut body, t.name.as_bytes());
        put(&mut body, t.extensions.join(" ").as_bytes());
    }
    let mut out = Vec::new();
    put(&mut out, &body);
    out
}

/// The request [`encode_request`] wrote; `None` when the input ends first.
fn read_request(input: &mut impl Read) -> Option<Request> {
    let mut len = [0; 4];
    input.read_exact(&mut len).ok()?;
    let mut body = Vec::new();
    let len = u64::from(u32::from_le_bytes(len));
    input.take(len).read_to_end(&mut body).ok()?;
    decode_request(&body)
}

fn decode_request(body: &[u8]) -> Option<Request> {
    let mut rest = body;
    let purpose = match take(&mut rest)? {
        b"o" => Purpose::Open,
        b"s" => Purpose::Save,
        b"f" => Purpose::Folder,
        _ => return None,
    };
    let title = take_text(&mut rest)?;
    let folder = Some(take(&mut rest)?).filter(|f| !f.is_empty()).map(|f| PathBuf::from(OsStr::from_bytes(f)));
    let name = take_text(&mut rest)?;
    let owner = take_text(&mut rest)?.strip_prefix("x11:").and_then(|id| u32::from_str_radix(id, 16).ok()).map(Owner::X11);
    let mut types = Vec::new();
    while !rest.is_empty() {
        let name = take_text(&mut rest)?;
        types.push(FileType { name, extensions: take_text(&mut rest)?.split_whitespace().map(str::to_string).collect() });
    }
    Some(Request { purpose, title, folder, name, types, owner })
}

/// The answer: a letter for what it is, then the path's bytes or why it failed.
fn encode_answer(a: &Answer) -> Vec<u8> {
    let (kind, rest): (u8, &[u8]) = match a {
        Answer::Chosen(path) => (b'p', path.as_os_str().as_bytes()),
        Answer::Cancelled => (b'c', b""),
        Answer::NoDialog => (b'n', b""),
        Answer::Failed(why) => (b'f', why.as_bytes()),
    };
    let mut out = vec![kind];
    out.extend_from_slice(rest);
    out
}

fn decode_answer(said: &[u8]) -> Option<Answer> {
    let (kind, rest) = said.split_first()?;
    Some(match kind {
        b'p' => Answer::Chosen(PathBuf::from(OsString::from_vec(rest.to_vec()))),
        b'c' => Answer::Cancelled,
        b'n' => Answer::NoDialog,
        b'f' => Answer::Failed(String::from_utf8_lossy(rest).into_owned()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What goes through the pipes comes out as it went in, a path that is not UTF-8 too; a
    /// request cut short is none.
    #[test]
    fn requests_and_answers_go_through_the_pipes() {
        let odd = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff folder/\xc3\xbc"));
        let full = Request {
            purpose: Purpose::Save,
            title: "Save “Umsätze”".into(),
            folder: Some(odd.clone()),
            name: "Umsätze 2026.sql".into(),
            types: vec![FileType::new("SQL files", &["sql", "ddl"]), FileType::new("Anything", &[])],
            owner: Some(Owner::X11(0x4a0_0007)),
        };
        let bare = Request { purpose: Purpose::Open, title: String::new(), folder: None, name: String::new(), types: Vec::new(), owner: None };
        for r in [full, bare] {
            let sent = encode_request(&r);
            assert_eq!(read_request(&mut sent.as_slice()), Some(r.clone()));
            // What follows, or a pipe that stays open, is not waited for.
            let more = [sent.as_slice(), b"more"].concat();
            assert_eq!(read_request(&mut more.as_slice()), Some(r));
            for cut in [0, 3, sent.len() - 1] {
                assert_eq!(read_request(&mut &sent[..cut]), None, "cut at {cut}");
            }
        }
        for a in [Answer::Chosen(odd), Answer::Cancelled, Answer::NoDialog, Answer::Failed("Why.".into())] {
            assert_eq!(decode_answer(&encode_answer(&a)), Some(a));
        }
        assert_eq!(decode_answer(b""), None, "the helper ended without a word");
    }
}
