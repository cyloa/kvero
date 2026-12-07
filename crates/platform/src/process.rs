//! Other processes of this machine, as far as the app needs to know about them.
//!
//! How a system answers lives in one module per system: `unix.rs` (signals, `gethostname`, and
//! on Linux `prctl`), `windows.rs` (process handles, Windows Error Reporting), and
//! `unsupported.rs` elsewhere.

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

/// Whether a process with this id runs. Used to tell a file a crashed instance left behind (a
/// scratch database, a temporary file: [`crate::paths::owned_file`]) from one another running
/// instance still uses. Where the system cannot say, a process counts as running, so nothing in
/// use is ever removed.
pub fn is_alive(pid: u32) -> bool {
    sys::is_alive(pid)
}

/// The user this process runs as, where the system has numeric user ids: OpenSSH's `%i`, and
/// where Linux puts the session's runtime folder. Windows names users by SID, and has nothing
/// these callers could use, so there it is `None` (and `%i` stays as written).
pub fn user_id() -> Option<u32> {
    sys::user_id()
}

/// The name of the user this process runs as: `$USER`, which Unix sets, else `$USERNAME`, which
/// Windows sets (both are asked on every system), else the account's own name from the system
/// (Unix's password database, as OpenSSH reads it). A variable set empty (as some service
/// managers leave `USER`) names nobody and is passed over. `None` when none of them names one
/// (or not in valid Unicode): the caller then takes the default of what it logs in to.
pub fn user_name() -> Option<String> {
    let named = |var: &str| std::env::var(var).ok().filter(|v| !v.is_empty());
    named("USER").or_else(|| named("USERNAME")).or_else(sys::account_name)
}

/// This process's environment variables, as a program it starts inherits them: each whose name
/// is valid Unicode, with its value (anything in it that is not, replaced as `to_string_lossy`
/// replaces it), in the system's order. Look a name up with [`same_variable`].
pub fn environment() -> Vec<(String, String)> {
    std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.to_string_lossy().into_owned()))).collect()
}

/// Whether `a` and `b` name the same environment variable: on Windows whatever their case (in
/// ASCII), as Windows looks variables up there; elsewhere only when they are the same.
pub fn same_variable(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// The name of this machine, as `gethostname` gives it: what OpenSSH's `%l` token stands for,
/// and what its `%L` and `%C` are made from. On Windows the DNS host name in the case it was
/// set in, which is what Winsock's `gethostname` (and so Windows' OpenSSH) gives as well; the
/// NetBIOS name (`%COMPUTERNAME%`) is the upper case one, used only when there is no DNS name.
/// `None` where the system cannot say.
pub fn host_name() -> Option<String> {
    sys::host_name()
}

/// Keeps what this process holds in memory (result rows, passwords) out of crash dumps and
/// away from other processes, as far as the system offers. Whether it worked.
///
/// On Linux it marks the process as not dumpable (`PR_SET_DUMPABLE` 0): no core dump is
/// written, and no other process of the user can read its memory through `/proc/<pid>/mem` or
/// attach a debugger.
///
/// On Windows it asks Windows Error Reporting to leave the heap out of the report of a crash
/// or a hang (`WER_FAULT_REPORTING_FLAG_NOHEAP`), for this process only and until it ends.
/// That is all Windows offers a process for itself: the stacks still go into a report, a
/// dump an administrator configured (`LocalDumps`) or a debugger takes is not asked, and any
/// process of the same user can open this one and read its memory, which a process cannot
/// forbid (its owner may always change its access list).
pub fn set_non_dumpable() -> bool {
    sys::set_non_dumpable()
}

/// Whether this process may dump what it holds, for tests and `--check-sandbox`: on Linux
/// whether it may dump core, on Windows whether a crash report may take its heap (see
/// [`set_non_dumpable`]).
pub fn is_dumpable() -> Option<bool> {
    sys::is_dumpable()
}

/// Keeps a child from opening a console window of its own. The app is a GUI program on
/// Windows, which has no console, so every console program it starts (`ssh -W` and the like)
/// would otherwise get a window: there it sets `CREATE_NO_WINDOW`. Elsewhere it does nothing.
/// The `ssh` crate makes tokio's command from the std one this changes.
pub fn hide_console(cmd: &mut std::process::Command) {
    sys::hide_console(cmd);
}

/// Starts the child in a process group of its own, so that [`ProcessGroup::end`] can end it
/// together with the processes it started. Programs such as the Azure CLI are a script that
/// starts the real program as a child: ending only the script would leave that running. On
/// Unix it sets the child's process group. On Windows the child starts suspended, and hidden as
/// with [`hide_console`]: [`ProcessGroup::of`] puts it into a job object of its own and then
/// lets it run, so it must be made right after the child started.
pub fn own_group(cmd: &mut std::process::Command) {
    sys::own_group(cmd);
}

/// Ends the Unix process group the child with id `pid` leads, started with [`own_group`]: for
/// a test that knows only the id. Does nothing on Windows, whose group is a job object only a
/// [`ProcessGroup`] holds.
pub fn end_group(pid: u32) {
    sys::end_group(pid);
}

/// A child started with [`own_group`] and every process it starts, as one: what ends them all
/// when the child runs out of time, or when whoever waited for it gave up before it ended. The
/// caller still ends and reaps the child itself. Dropping it ends nothing: a program that ended
/// may leave a process running on purpose.
///
/// On Unix it is the child's process group. On Windows it is a job object the child, started
/// suspended, is put into before it runs, so every process it starts is in it too. Where the
/// system refuses the job the child runs all the same, and only the caller's own end of it is
/// left.
pub struct ProcessGroup(sys::Group);

impl ProcessGroup {
    /// The group of the child with id `pid`, which [`own_group`] started in a group of its own.
    /// Made right after the child started: on Windows the child runs only from here on.
    pub fn of(pid: u32) -> ProcessGroup {
        ProcessGroup(sys::Group::of(pid))
    }

    /// Ends every process of the group that still runs.
    pub fn end(&self) {
        self.0.end();
    }
}

/// The name to start a command-line tool by that its installer puts in place as a script (the
/// Azure CLI's `az`): on Windows its batch file, `name.cmd`, as starting a program there by a
/// bare name finds only an `.exe`; elsewhere `name` itself.
pub fn script_command(name: &str) -> std::path::PathBuf {
    if cfg!(windows) { format!("{name}.cmd").into() } else { name.into() }
}

/// Lets the file at `path` run as a program, for scripts written to stand in for another program
/// (the tests' fake Azure CLI). On Unix it sets the execute bits; elsewhere the file's name says
/// whether it runs, and nothing changes.
pub fn make_executable(path: &std::path::Path) -> std::io::Result<()> {
    sys::make_executable(path)
}

#[cfg(test)]
mod tests {
    /// Run in a child of its own, so the test process keeps its flag.
    #[test]
    fn a_process_can_give_up_its_dumps() {
        if std::env::var_os("KVERO_TEST_NON_DUMPABLE").is_some() {
            assert!(super::set_non_dumpable());
            if kvero_testkit::skip_under_wine("Wine's WerGetFlags is a stub that gives back none of what WerSetFlags set") {
                return;
            }
            assert_eq!(super::is_dumpable(), Some(false));
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let st = std::process::Command::new(exe)
            .args(["--exact", "process::tests::a_process_can_give_up_its_dumps", "--nocapture"])
            .env("KVERO_TEST_NON_DUMPABLE", "1")
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(super::is_dumpable(), Some(true), "the test process itself is untouched");
    }

    /// The name is the one the system's own `hostname` prints, where there is one to ask. On
    /// Windows that is the DNS host name as well, in the case it was set in.
    #[test]
    fn host_name_is_the_systems() {
        let name = super::host_name().expect("a host name");
        assert!(!name.is_empty() && !name.contains('\0'), "{name:?}");
        if kvero_testkit::skip_under_wine("Wine's hostname.exe prints the NetBIOS name, in upper case, not the DNS host name") {
            return;
        }
        let Ok(out) = std::process::Command::new("hostname").stdin(std::process::Stdio::null()).output() else {
            eprintln!("no hostname program to compare with");
            return;
        };
        if out.status.success() {
            assert_eq!(name, String::from_utf8_lossy(&out.stdout).trim());
        }
    }

    /// The environment is the process's, as `std::env` reads it one by one: a name that is set
    /// is found with its value, under its own name and on Windows in any case, and one that is
    /// not set is not found. Asked in a child of its own, as the environment is shared by all
    /// tests.
    #[test]
    fn the_environment_is_the_processs() {
        if std::env::var_os("KVERO_TEST_ENVIRONMENT").is_some() {
            let vars = super::environment();
            let find = |name: &str| vars.iter().find(|(n, _)| super::same_variable(n, name)).map(|(_, v)| v.as_str());
            assert_eq!(find("KVERO_TEST_ENVIRONMENT"), Some("a value 100%"));
            assert_eq!(find("KVERO_TEST_UNSET"), None);
            assert_eq!(find("kvero_test_environment").is_some(), cfg!(windows));
            for (name, value) in &vars {
                assert_eq!(std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()).as_ref(), Some(value), "{name}");
            }
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let st = std::process::Command::new(exe)
            .args(["--exact", "process::tests::the_environment_is_the_processs"])
            .env("KVERO_TEST_ENVIRONMENT", "a value 100%")
            .env_remove("KVERO_TEST_UNSET")
            .status()
            .unwrap();
        assert!(st.success());
    }

    /// `$USER` names the user, else `$USERNAME`, else the system's account (`-`). Each case runs
    /// in a child of its own with the environment it needs, as the test process's environment is
    /// shared by all tests.
    #[test]
    fn user_name_is_user_then_username() {
        if let Ok(want) = std::env::var("KVERO_TEST_USER_NAME") {
            let want = if want == "-" { super::sys::account_name() } else { Some(want) };
            assert_eq!(super::user_name(), want);
            return;
        }
        let exe = std::env::current_exe().unwrap();
        for (user, username, want) in
            [(Some("ann"), Some("bob"), "ann"), (None, Some("bob"), "bob"), (None, None, "-"), (Some(""), Some("bob"), "bob"), (Some(""), None, "-")]
        {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "process::tests::user_name_is_user_then_username"])
                .env("KVERO_TEST_USER_NAME", want)
                .env_remove("USER")
                .env_remove("USERNAME")
                .envs(user.map(|u| ("USER", u)))
                .envs(username.map(|u| ("USERNAME", u)));
            assert!(cmd.status().unwrap().success(), "USER={user:?} USERNAME={username:?}");
        }
    }

    /// The account's own name is the one `id -un` reads from the same database.
    #[cfg(unix)]
    #[test]
    fn the_account_has_its_name() {
        let Ok(out) = std::process::Command::new("id").arg("-un").output() else { return };
        if out.status.success() {
            assert_eq!(super::sys::account_name().as_deref(), Some(String::from_utf8_lossy(&out.stdout).trim()));
        }
    }

    /// A child with its console hidden still runs; on Unix the command is left as it was.
    #[test]
    fn a_hidden_console_changes_nothing_else() {
        let exe = std::env::current_exe().unwrap();
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--exact", "process::tests::none"]).stdout(std::process::Stdio::null());
        let before = format!("{cmd:?}");
        super::hide_console(&mut cmd);
        if cfg!(unix) {
            assert_eq!(format!("{cmd:?}"), before);
        }
        assert!(cmd.status().unwrap().success());
    }

    /// A tool installed as a script is started by its batch file on Windows, by its name
    /// elsewhere.
    #[test]
    fn a_script_command_is_the_batch_file_on_windows() {
        let want = if cfg!(windows) { "az.cmd" } else { "az" };
        assert_eq!(super::script_command("az"), std::path::PathBuf::from(want));
    }

    #[test]
    fn this_process_is_alive() {
        assert!(super::is_alive(std::process::id()));
        assert!(!super::is_alive(0));
    }

    /// A child that has ended is not alive, also while its handle is still open (on Windows
    /// the process object stays until `child` goes, and only its exit code tells).
    #[test]
    fn an_ended_child_is_not_alive() {
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe).args(["--exact", "process::tests::none"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        assert!(!super::is_alive(pid), "{pid}");
    }

    /// A child started in a group of its own runs once its group is made (on Windows it starts
    /// suspended until then), and ending the group ends it.
    #[test]
    fn a_child_in_a_group_of_its_own_runs_and_ends_with_it() {
        if std::env::var_os("KVERO_TEST_SLEEP").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let start = |filter: &str| {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", filter]).env("KVERO_TEST_SLEEP", "1").stdout(std::process::Stdio::null());
            super::hide_console(&mut cmd);
            super::own_group(&mut cmd);
            let child = cmd.spawn().unwrap();
            let group = super::ProcessGroup::of(child.id());
            (child, group)
        };
        let (mut done, _group) = start("process::tests::none");
        assert!(done.wait().unwrap().success(), "a child that runs to its end");
        let (mut sleeping, group) = start("process::tests::a_child_in_a_group_of_its_own_runs_and_ends_with_it");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(sleeping.try_wait().unwrap().is_none(), "it sleeps");
        group.end();
        let started = std::time::Instant::now();
        let ended = loop {
            if let Some(s) = sleeping.try_wait().unwrap() {
                break Some(s);
            }
            if started.elapsed() > std::time::Duration::from_secs(10) {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        if ended.is_none() {
            let _ = sleeping.kill();
        }
        assert!(ended.is_some_and(|s| !s.success()), "ended with its group: {ended:?}");
    }

    /// Ending the group of a child that started one of its own ends that one too: a shell
    /// starts a `sleep` and waits for it, as the Azure CLI's script waits for its Python.
    #[cfg(unix)]
    #[test]
    fn ending_a_group_ends_what_the_child_started() {
        use std::io::BufRead;
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 60 & echo $!; wait"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped());
        super::own_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let sleep: u32 = line.trim().parse().unwrap();
        assert!(super::is_alive(sleep));
        super::end_group(child.id());
        assert!(!child.wait().unwrap().success());
        // The `sleep` was the shell's child; whoever takes it over reaps it, which takes a moment.
        let gone = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            !super::is_alive(sleep)
        });
        assert!(gone, "the shell's child {sleep} is still running");
    }
}
