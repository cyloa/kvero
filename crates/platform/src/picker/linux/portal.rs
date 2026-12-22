//! The desktop portal's file chooser: `org.freedesktop.portal.FileChooser` on the session bus,
//! which shows the dialog of the desktop that runs (GNOME's, KDE's, or one the user set up).
//!
//! The call returns at once with the path of a request object, and what the user chose comes as
//! that object's `Response` signal. The object's path is made from the connection's name and a
//! token of the caller's, so the signal is subscribed to before the call is made and none is
//! missed; a portal that names the object otherwise is followed.

use std::ffi::OsString;
use std::os::fd::RawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dbus::arg::{Append, Arg, IterAppend, PropMap, Variant, prop_cast};
use dbus::channel::{BusType, Channel, default_reply};
use dbus::message::MessageType;
use dbus::{Message, Path, Signature};

use crate::picker::{ALL_FILES, Answer, Owner, Purpose, Request};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const OBJECT: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";
const BUS: &str = "org.freedesktop.DBus";

/// How long the portal may take to say that it shows the dialog. The bus may have to start it
/// first, and it the desktop's part of it. The dialog itself may then stay for as long as it
/// likes.
const SHOWS_WITHIN: Duration = Duration::from_secs(30);

/// Shows the dialog on the user's session bus and waits for what comes of it; `None` when the
/// app closed its end `app` first, for which the dialog is closed.
pub(super) fn choose(request: &Request, app: RawFd) -> Option<Answer> {
    match Channel::get_private(BusType::Session) {
        Ok(bus) => ask(bus, request, app),
        Err(_) => Some(Answer::NoDialog),
    }
}

fn failed(why: &str) -> Answer {
    Answer::Failed(format!("The system's file dialog {why}."))
}

/// [`choose`] on the bus `bus`.
fn ask(mut bus: Channel, request: &Request, app: RawFd) -> Option<Answer> {
    let token = format!("kvero{}", std::process::id());
    let me = bus.unique_name().unwrap_or_default().trim_start_matches(':').replace('.', "_");
    let mut handle = format!("{OBJECT}/request/{me}/{token}");
    bus.set_watch_enabled(true);
    subscribe(&bus, &response_of(&handle));
    // The portal going away while the dialog is open takes the dialog with it, and says nothing.
    subscribe(&bus, &format!("type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{PORTAL}'"));
    let Some(call) = call(request, &token).and_then(|m| bus.send(m).ok()) else { return Some(failed("could not be asked for")) };
    bus.flush();

    let asked = Instant::now();
    let mut shown = false;
    loop {
        let connected = bus.read_write(Some(Duration::ZERO)).is_ok();
        while let Some(mut msg) = bus.pop_message() {
            match msg.msg_type() {
                MessageType::MethodReturn if msg.get_reply_serial() == Some(call) => {
                    shown = true;
                    if let Some(named) = msg.get1::<Path>()
                        && *named != *handle
                    {
                        handle = named.to_string();
                        subscribe(&bus, &response_of(&handle));
                    }
                }
                MessageType::Error if msg.get_reply_serial() == Some(call) => return Some(refused(&mut msg)),
                MessageType::Signal => match msg.member().as_deref() {
                    Some("Response") if msg.interface().as_deref() == Some(REQUEST) && msg.path().as_deref() == Some(handle.as_str()) => {
                        return Some(response(&msg));
                    }
                    Some("NameOwnerChanged") => {
                        let (name, before, _) = msg.get3::<&str, &str, &str>();
                        if name == Some(PORTAL) && before.is_some_and(|b| !b.is_empty()) {
                            return Some(failed("ended without an answer"));
                        }
                    }
                    _ => {}
                },
                MessageType::MethodCall => {
                    if let Some(reply) = default_reply(&msg) {
                        let _ = bus.send(reply);
                    }
                }
                _ => {}
            }
        }
        if !connected {
            return Some(failed("ended without an answer"));
        }
        let left = (!shown).then(|| SHOWS_WITHIN.saturating_sub(asked.elapsed()));
        if left == Some(Duration::ZERO) {
            close(&bus, &handle);
            return Some(failed("did not open"));
        }
        if app_gone(bus.watch().fd, app, left) {
            close(&bus, &handle);
            return None;
        }
    }
}

/// Waits until the bus has something, the app closed its end, or `left` is over. Whether the
/// app closed its end.
fn app_gone(bus: RawFd, app: RawFd, left: Option<Duration>) -> bool {
    let mut fds = [bus, app].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    let ms = left.map_or(-1, |d| i32::try_from(d.as_millis()).unwrap_or(i32::MAX).max(1));
    // SAFETY: two valid pollfds, as many as said.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
    // The app sends nothing after its request, so anything there is the end of it.
    n > 0 && fds[1].revents != 0
}

/// The rule for the answer of the request at `handle`.
fn response_of(handle: &str) -> String {
    format!("type='signal',sender='{PORTAL}',interface='{REQUEST}',member='Response',path='{handle}'")
}

/// Asks the bus for the signals `rule` matches. The bus takes messages in order, so they come
/// from whatever is sent after this; its reply says nothing worth waiting for.
fn subscribe(bus: &Channel, rule: &str) {
    if let Ok(m) = Message::new_method_call(BUS, "/org/freedesktop/DBus", BUS, "AddMatch") {
        let _ = bus.send(m.append1(rule));
    }
}

/// Closes the dialog of the request at `handle`.
fn close(bus: &Channel, handle: &str) {
    if let Ok(m) = Message::new_method_call(PORTAL, handle, REQUEST, "Close") {
        let _ = bus.send(m);
        bus.flush();
    }
}

/// Text as D-Bus takes it, which has no NUL in it.
fn plain(s: &str) -> String {
    s.replace('\0', "")
}

/// The call that shows the dialog.
fn call(r: &Request, token: &str) -> Option<Message> {
    let method = if r.purpose == Purpose::Save { "SaveFile" } else { "OpenFile" };
    let owner = match r.owner {
        Some(Owner::X11(id)) => format!("x11:{id:x}"),
        _ => String::new(),
    };
    let mut m = Message::new_method_call(PORTAL, OBJECT, CHOOSER, method).ok()?.append2(owner, plain(&r.title));
    IterAppend::new(&mut m).append_dict(&Signature::make::<String>(), &Signature::make::<Variant<u8>>(), |options| {
        option(options, "handle_token", token);
        if r.purpose == Purpose::Folder {
            option(options, "directory", true);
        }
        if r.purpose == Purpose::Save && !r.name.is_empty() {
            option(options, "current_name", plain(&r.name));
        }
        // As the system has it, which need not be UTF-8, with a NUL at its end.
        if let Some(f) = r.folder.as_ref().filter(|f| f.is_dir()) {
            option(options, "current_folder", f.as_os_str().as_bytes().iter().copied().chain([0]).collect::<Vec<u8>>());
        }
        let filters = filters(r);
        if !filters.is_empty() {
            option(options, "filters", filters);
        }
    });
    Some(m)
}

fn option<T: Arg + Append>(options: &mut IterAppend, name: &str, value: T) {
    options.append_dict_entry(|e| {
        e.append(name);
        e.append(Variant(value));
    });
}

/// The kinds of file, each with its patterns (0: a pattern, not a MIME type), and all files
/// after them; none when there is nothing to choose between. Patterns are matched to the letter,
/// so an extension is there in upper case too.
fn filters(r: &Request) -> Vec<(String, Vec<(u32, String)>)> {
    if r.types.is_empty() || r.purpose == Purpose::Folder {
        return Vec::new();
    }
    let mut out: Vec<_> = r
        .types
        .iter()
        .map(|t| {
            let patterns = t.extensions.iter().flat_map(|e| [format!("*.{e}"), format!("*.{}", e.to_uppercase())]);
            (plain(&t.name), patterns.map(|p| (0, plain(&p))).collect())
        })
        .collect();
    out.push((ALL_FILES.to_string(), vec![(0, "*".to_string())]));
    out
}

/// What the error the portal, or the bus in its place, answered the call with means.
fn refused(msg: &mut Message) -> Answer {
    let Err(e) = msg.as_result() else { return failed("could not be shown") };
    match e.name().unwrap_or_default().trim_start_matches("org.freedesktop.DBus.Error.") {
        // No portal, or one without a file chooser.
        "ServiceUnknown" | "NameHasNoOwner" | "Spawn.ServiceNotFound" | "UnknownMethod" | "UnknownInterface" | "UnknownObject" => Answer::NoDialog,
        _ => failed(&format!("could not be shown: {}", e.message().unwrap_or("no reason given").trim_end_matches('.'))),
    }
}

/// The `Response` signal: 0 with the files chosen, 1 for cancelled, anything else for a dialog
/// that ended some other way.
fn response(msg: &Message) -> Answer {
    match msg.read2::<u32, PropMap>() {
        Ok((0, results)) => match prop_cast::<Vec<String>>(&results, "uris").and_then(|u| u.first()) {
            Some(uri) => file_of(uri).map_or_else(|| failed("gave something that is not a file of this computer"), Answer::Chosen),
            None => failed("ended without an answer"),
        },
        Ok((1, _)) => Answer::Cancelled,
        _ => failed("ended without an answer"),
    }
}

/// The path a `file:` URI names, byte for byte: a `%` with two hex digits is the byte they
/// give, which is how a space, an umlaut and a byte that is no UTF-8 come. `None` for another
/// scheme, a file of another host, and what no path can hold.
fn file_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, _) = rest.split_once('/')?;
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let raw = &rest.as_bytes()[host.len()..];
    let mut path = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let byte = match raw[i] {
            b'%' => {
                let digit = |k: usize| raw.get(k).and_then(|&b| char::from(b).to_digit(16));
                let byte = digit(i + 1)? * 16 + digit(i + 2)?;
                i += 2;
                byte as u8
            }
            b => b,
        };
        if byte == 0 {
            return None;
        }
        path.push(byte);
        i += 1;
    }
    Some(PathBuf::from(OsString::from_vec(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn uris_become_paths() {
        let path = |uri: &str| file_of(uri).map(|p| p.into_os_string().into_vec());
        assert_eq!(path("file:///home/me/orders.sql").unwrap(), b"/home/me/orders.sql");
        assert_eq!(path("file:///a%20b/Ums%C3%A4tze%25.sql").unwrap(), "/a b/Umsätze%.sql".as_bytes());
        assert_eq!(path("file:///a%2fb%23%3F").unwrap(), b"/a/b#?");
        assert_eq!(path("file:///old%ff%E4.sql").unwrap(), b"/old\xff\xe4.sql", "a name in Latin-1");
        assert_eq!(path("file://localhost/x").unwrap(), b"/x");
        // `+` is itself in a path, not a space.
        assert_eq!(path("file:///a+b").unwrap(), b"/a+b");
        for bad in ["file://server/x", "smb://server/x", "/x", "file://", "file:///a%", "file:///a%2", "file:///a%zz", "file:///a%00b"] {
            assert_eq!(path(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_call_says_what_is_wanted() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(OsStr::from_bytes(b"\xff folder"));
        std::fs::create_dir(&folder).unwrap();
        let types = vec![crate::picker::FileType::new("SQL files", &["sql"])];
        let r =
            Request { purpose: Purpose::Save, title: "Sa\0ve".into(), folder: Some(folder.clone()), name: "x.sql".into(), types, owner: Some(Owner::X11(255)) };
        let read = |r: &Request| {
            let m = call(r, "token7").unwrap();
            let (owner, title, options) = m.read3::<String, String, PropMap>().unwrap();
            (m.member().unwrap().to_string(), owner, title, options)
        };
        let (member, owner, title, options) = read(&r);
        assert_eq!((member.as_str(), owner.as_str(), title.as_str()), ("SaveFile", "x11:ff", "Save"));
        assert_eq!(prop_cast::<String>(&options, "handle_token").unwrap(), "token7");
        assert_eq!(prop_cast::<String>(&options, "current_name").unwrap(), "x.sql");
        assert_eq!(prop_cast::<Vec<u8>>(&options, "current_folder").unwrap(), &[folder.as_os_str().as_bytes(), b"\0"].concat());
        assert_eq!(options["filters"].0.signature().to_string(), "a(sa(us))");
        assert_eq!(filters(&r), [("SQL files".into(), vec![(0, "*.sql".into()), (0, "*.SQL".into())]), ("All files".into(), vec![(0, "*".to_string())])]);
        assert!(!options.contains_key("directory"));

        // A folder; and a start folder that is not there is left out.
        let (member, owner, _, options) = read(&Request { purpose: Purpose::Folder, folder: Some("/no/such".into()), owner: None, ..r.clone() });
        assert_eq!((member.as_str(), owner.as_str()), ("OpenFile", ""));
        assert_eq!(prop_cast::<bool>(&options, "directory"), Some(&true));
        assert_eq!(options.len(), 2, "{options:?}");
        assert_eq!(read(&Request { purpose: Purpose::Open, types: Vec::new(), ..r }).3.len(), 2, "nothing to choose between: no filters");
    }
}
