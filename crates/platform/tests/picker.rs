//! The Linux file dialog through a real bus, with a portal written here in place of the
//! desktop's: what the portal is asked, what comes of its answers, and that the dialog ends
//! with the app.
//!
//! No dialog of the desktop can open here. The bus is a `dbus-daemon` of the test's own, in a
//! temporary folder, whose configuration starts no services (the usual one of a session would
//! start the real portal, which would then show a dialog). Its address is put into this
//! process's environment before anything else happens, the variables the user's bus and screen
//! could be found by are taken out, and the second process that asks for the dialog ends at
//! once when it is given any other address.
//!
//! The test is a program of its own, without the test harness: the dialog is asked for by
//! starting the running program again, and its `main` does what the app's does.

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::OsStr;
    use std::io::{BufRead, BufReader};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use dbus::arg::{PropMap, Variant, prop_cast};
    use dbus::channel::Channel;
    use dbus::{Message, Path as ObjectPath};
    use kvero_platform::picker::{self, Answer, Dialog, FileType, Owner, Purpose, Request};
    use kvero_platform::process;

    /// Holds the private bus's address a second time, so the helper can tell it is that one.
    const CHECK: &str = "KVERO_TEST_PRIVATE_BUS";
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const BUS: &str = "org.freedesktop.DBus";
    const REQUEST: &str = "org.freedesktop.portal.Request";
    /// How long anything here may take; a passing test waits only as long as it takes.
    const WITHIN: Duration = Duration::from_secs(20);

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a.starts_with("--file-dialog")) {
            let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
            if !address.starts_with("unix:path=/") || std::env::var(CHECK).ok() != Some(address) {
                eprintln!("the helper was not given the private bus");
                std::process::exit(99);
            }
        }
        picker::run_helper(&args);
        if args.iter().any(|a| a == "--list") {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let Some(daemon) = Daemon::start(dir.path()) else {
            println!("SKIPPED: the file dialog's tests need dbus-daemon, which is not installed");
            return;
        };
        // SAFETY: no other thread runs yet.
        unsafe {
            for var in ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "DBUS_STARTER_ADDRESS"] {
                std::env::remove_var(var);
            }
            std::env::set_var("XDG_RUNTIME_DIR", dir.path());
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &daemon.address);
            std::env::set_var(CHECK, &daemon.address);
        }
        // As the app is while it runs: the portal cannot look at such a process, only at the
        // helper it starts.
        assert!(process::set_non_dumpable());

        assert!(picker::available());
        no_portal();
        a_process_that_cannot_be_looked_at_is_refused(&daemon);
        a_file_is_chosen(&daemon);
        a_file_is_saved(&daemon);
        dialogs_that_choose_nothing(&daemon);
        dropping_the_dialog_closes_it(&daemon);
        a_portal_that_goes_ends_the_dialog(&daemon);
        drop(daemon);
        no_bus();
        println!("test result: ok. The file dialog, through a private bus");
    }

    /// The bus of this test: its `dbus-daemon`, ended when this is dropped.
    struct Daemon {
        child: Child,
        address: String,
    }

    impl Daemon {
        /// `None` when `dbus-daemon` is not installed.
        fn start(dir: &Path) -> Option<Daemon> {
            let config = dir.join("bus.conf");
            std::fs::write(
                &config,
                format!(
                    "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                     \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                     <busconfig><type>session</type><listen>unix:path={}/bus</listen><auth>EXTERNAL</auth>\
                     <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy>\
                     </busconfig>\n",
                    dir.display()
                ),
            )
            .unwrap();
            let mut child = match Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => panic!("dbus-daemon did not start: {e}"),
            };
            let mut address = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
            let daemon = Daemon { child, address: address.trim().to_string() };
            let ours = format!("unix:path={}/bus", dir.display());
            assert!(daemon.address.starts_with(&ours), "a bus elsewhere: {}", daemon.address);
            Some(daemon)
        }

        /// A connection to this bus and no other.
        fn connect(&self) -> Channel {
            let mut c = Channel::open_private(&self.address).unwrap();
            c.register().unwrap();
            c
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// What the portal does with a dialog it is asked for.
    enum Does {
        /// Answers with this code and these URIs.
        Responds(u32, &'static [&'static str]),
        /// The same, with a request object of another name than the caller expects, as portals
        /// before version 0.9 have it.
        RespondsElsewhere(&'static str),
        /// Refuses the call.
        Refuses,
        /// Shows it until it is closed.
        Waits,
    }

    /// A call the portal got.
    struct Asked {
        method: String,
        owner: String,
        title: String,
        options: PropMap,
    }

    /// The desktop portal of this test, for as long as it is held.
    struct Portal {
        asked: Receiver<Asked>,
        /// Something came to an end: a dialog closed by its caller.
        closed: Receiver<()>,
        stop: Arc<Mutex<bool>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Portal {
        fn start(bus: &Daemon, does: Does) -> Portal {
            let c = bus.connect();
            let own = Message::new_method_call(BUS, "/", BUS, "RequestName").unwrap().append2(PORTAL, 4u32);
            assert_eq!(c.send_with_reply_and_block(own, WITHIN).unwrap().get1::<u32>(), Some(1), "the portal's name");
            let (to_asked, asked) = channel();
            let (to_closed, closed) = channel();
            let stop = Arc::new(Mutex::new(false));
            let stopped = stop.clone();
            let thread = std::thread::spawn(move || {
                while !*stopped.lock().unwrap() {
                    let Ok(msg) = c.blocking_pop_message(Duration::from_millis(20)) else { return };
                    let Some(msg) = msg else { continue };
                    match msg.member().as_deref() {
                        Some("OpenFile" | "SaveFile") => {
                            if let Some(asked) = serve(&c, &msg, &does) {
                                let _ = to_asked.send(asked);
                            }
                        }
                        Some("Close") if msg.interface().as_deref() == Some(REQUEST) => {
                            let _ = to_closed.send(());
                        }
                        _ => {}
                    }
                }
            });
            Portal { asked, closed, stop, thread: Some(thread) }
        }

        fn asked(&self) -> Asked {
            self.asked.recv_timeout(WITHIN).expect("the portal is asked")
        }
    }

    impl Drop for Portal {
        /// Ends the portal, and its name on the bus with it.
        fn drop(&mut self) {
            *self.stop.lock().unwrap() = true;
            let _ = self.thread.take().unwrap().join();
        }
    }

    /// Whether the process behind the bus name `name` can be looked at, as the desktop's portal
    /// checks before it does anything. Looked at from another process, as the portal is one: a
    /// process can always look at itself, and this portal runs in the one that asks.
    fn can_look_at(c: &Channel, name: &str) -> bool {
        let ask = Message::new_method_call(BUS, "/", BUS, "GetConnectionUnixProcessID").unwrap().append1(name);
        let pid: u32 = c.send_with_reply_and_block(ask, WITHIN).unwrap().read1().unwrap();
        Command::new("ls").arg(format!("/proc/{pid}/root/")).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success()
    }

    /// Answers a call for a dialog as `does` says; what was asked, unless the caller was
    /// refused.
    fn serve(c: &Channel, msg: &Message, does: &Does) -> Option<Asked> {
        let caller = msg.sender().unwrap().to_string();
        let refuse = |why: &str| {
            let why = std::ffi::CString::new(why).unwrap();
            let _ = c.send(msg.error(&"org.freedesktop.portal.Error.NotAllowed".into(), &why));
            c.flush();
        };
        if !can_look_at(c, &caller) {
            refuse("Portal operation not allowed: Unable to open /proc/<pid>/root");
            return None;
        }
        let (owner, title, options) = msg.read3::<String, String, PropMap>().unwrap();
        let token = prop_cast::<String>(&options, "handle_token").unwrap();
        let ours = format!("/org/freedesktop/portal/desktop/request/{}/{token}", caller[1..].replace('.', "_"));
        let respond = |handle: &str, code: u32, uris: &[&str]| {
            let mut results = PropMap::new();
            if code == 0 {
                results.insert("uris".into(), Variant(Box::new(uris.iter().map(|u| u.to_string()).collect::<Vec<String>>())));
            }
            let mut signal = Message::new_signal(handle, REQUEST, "Response").unwrap().append2(code, results);
            signal.set_destination(Some(caller.as_str().into()));
            c.send(signal).unwrap();
        };
        let opened = |handle: &str| c.send(msg.return_with_args((ObjectPath::from(handle.to_string()),))).unwrap();
        match does {
            // The answer goes out at once, before the caller could subscribe to it only now.
            Does::Responds(code, uris) => {
                respond(&ours, *code, uris);
                opened(&ours);
            }
            Does::RespondsElsewhere(uri) => {
                let other = "/org/freedesktop/portal/desktop/request/17";
                opened(other);
                c.flush();
                std::thread::sleep(Duration::from_millis(300));
                respond(other, 0, &[uri]);
            }
            Does::Refuses => refuse("No thanks."),
            Does::Waits => {
                opened(&ours);
            }
        }
        c.flush();
        Some(Asked { method: msg.member().unwrap().to_string(), owner, title, options })
    }

    fn request(purpose: Purpose) -> Request {
        Request { purpose, title: "Open a SQL file".into(), folder: None, name: String::new(), types: Vec::new(), owner: None }
    }

    fn open(r: Request) -> (Dialog, Receiver<Answer>) {
        let (tx, rx) = channel();
        let dialog = picker::open(r, move |a| tx.send(a).unwrap()).unwrap();
        (dialog, rx)
    }

    fn answer(r: Request) -> Answer {
        let (_dialog, answer) = open(r);
        answer.recv_timeout(WITHIN).expect("an answer")
    }

    fn no_portal() {
        assert_eq!(answer(request(Purpose::Open)), Answer::NoDialog, "nobody has the portal's name");
    }

    /// Why there is a second process: this one, asking itself, is refused.
    fn a_process_that_cannot_be_looked_at_is_refused(bus: &Daemon) {
        let _portal = Portal::start(bus, Does::Waits);
        let call = Message::new_method_call(PORTAL, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.FileChooser", "OpenFile").unwrap();
        let why = bus.connect().send_with_reply_and_block(call, WITHIN).unwrap_err();
        assert_eq!(why.name(), Some("org.freedesktop.portal.Error.NotAllowed"));
    }

    fn a_file_is_chosen(bus: &Daemon) {
        let dir = tempfile::tempdir().unwrap();
        let portal = Portal::start(bus, Does::Responds(0, &["file:///tmp/a%20b/Ums%C3%A4tze%20100%25%ff.sql", "file:///second"]));
        let r = Request {
            folder: Some(dir.path().into()),
            types: vec![FileType::new("SQL files", &["sql"])],
            owner: Some(Owner::X11(0x1c0_0003)),
            ..request(Purpose::Open)
        };
        assert_eq!(answer(r), Answer::Chosen(PathBuf::from(OsStr::from_bytes(b"/tmp/a b/Ums\xc3\xa4tze 100%\xff.sql"))));
        let asked = portal.asked();
        assert_eq!((asked.method.as_str(), asked.owner.as_str(), asked.title.as_str()), ("OpenFile", "x11:1c00003", "Open a SQL file"));
        let folder = [dir.path().as_os_str().as_bytes(), b"\0"].concat();
        assert_eq!(prop_cast::<Vec<u8>>(&asked.options, "current_folder"), Some(&folder));
        assert!(asked.options.contains_key("filters"));
        drop(portal);

        let _older = Portal::start(bus, Does::RespondsElsewhere("file:///x"));
        assert_eq!(answer(request(Purpose::Folder)), Answer::Chosen("/x".into()), "a request object of another name is followed");
    }

    fn a_file_is_saved(bus: &Daemon) {
        let portal = Portal::start(bus, Does::Responds(0, &["file:///tmp/new.sql"]));
        assert_eq!(answer(Request { name: "Umsätze.sql".into(), ..request(Purpose::Save) }), Answer::Chosen("/tmp/new.sql".into()));
        let asked = portal.asked();
        assert_eq!(asked.method, "SaveFile");
        assert_eq!(prop_cast::<String>(&asked.options, "current_name").map(String::as_str), Some("Umsätze.sql"));
    }

    fn dialogs_that_choose_nothing(bus: &Daemon) {
        let of = |does: Does| {
            let _portal = Portal::start(bus, does);
            answer(request(Purpose::Open))
        };
        let ended = Answer::Failed("The system's file dialog ended without an answer.".into());
        assert_eq!(of(Does::Responds(1, &[])), Answer::Cancelled);
        assert_eq!(of(Does::Responds(2, &[])), ended);
        assert_eq!(of(Does::Responds(0, &[])), ended);
        assert_eq!(
            of(Does::Responds(0, &["smb://server/x.sql"])),
            Answer::Failed("The system's file dialog gave something that is not a file of this computer.".into())
        );
        assert_eq!(of(Does::Refuses), Answer::Failed("The system's file dialog could not be shown: No thanks.".into()));
    }

    fn dropping_the_dialog_closes_it(bus: &Daemon) {
        let portal = Portal::start(bus, Does::Waits);
        let started = Instant::now();
        let (dialog, answer) = open(request(Purpose::Open));
        assert!(started.elapsed() < Duration::from_secs(1), "opening does not wait for the dialog");
        portal.asked();
        assert!(answer.recv_timeout(Duration::from_millis(200)).is_err(), "it stays open");
        drop(dialog);
        portal.closed.recv_timeout(WITHIN).expect("the dialog is closed");
        assert!(matches!(answer.recv_timeout(WITHIN), Ok(Answer::Failed(_))), "the helper ended without a word");
    }

    fn a_portal_that_goes_ends_the_dialog(bus: &Daemon) {
        let portal = Portal::start(bus, Does::Waits);
        let (_dialog, answer) = open(request(Purpose::Open));
        portal.asked();
        drop(portal);
        assert_eq!(answer.recv_timeout(WITHIN).unwrap(), Answer::Failed("The system's file dialog ended without an answer.".into()));
    }

    /// The bus is gone, its address still there.
    fn no_bus() {
        assert_eq!(answer(request(Purpose::Open)), Answer::NoDialog);
    }
}
