//! Tests of the system ssh backend: its config, its command line, and how it reads what ssh says.

use super::*;
use crate::testing::{Step, say};
use crate::{Stage, Unreached, Via};

#[test]
fn jump_chain_for_the_system_ssh() {
    let mut first = SshProfile::new("a", "gw.example", SshAuth::Agent);
    first.user = Some("me".into());
    let mut second = SshProfile::new("b", "fe80::1", SshAuth::Agent);
    second.port = Some(2222);
    second.jump = Some(Box::new(first));
    let mut target = SshProfile::new("t", "db-host", SshAuth::Agent);
    assert_eq!(jump_spec(&target), Ok(None));
    target.jump = Some(Box::new(second));
    assert_eq!(jump_spec(&target), Ok(Some("me@gw.example,[fe80::1]:2222".to_owned())));
}

#[test]
fn shell_syntax_in_names_is_refused() {
    assert!(check_plain("db.example", false).is_ok());
    assert!(check_plain("me@corp", true).is_ok());
    // The second line is what known_hosts reads as other hosts (`known_hosts::check_name`).
    for bad in [
        "a;b", "$(id)", "a b", "`x`", "-oProxyCommand=x", "a|b", "", //
        "a,b", "*", "a?", "!a", "#a", "@a", "a\nb",
    ] {
        assert!(check_plain(bad, false).is_err(), "{bad}");
    }
    assert!(check_plain("me@corp", false).is_err());
    let mut target = SshProfile::new("t", "db", SshAuth::Agent);
    target.jump = Some(Box::new(SshProfile::new("j", "gw;reboot", SshAuth::Agent)));
    assert!(jump_spec(&target).unwrap_err().contains("gw;reboot"));
}

/// The SSH host `tester@127.0.0.1:32768` behind `jumps` jump hosts, `me@gw1.example:22` the
/// nearest, as the error texts name them.
fn hops_behind(jumps: usize) -> Vec<HopName> {
    let mut p = SshProfile::new("t", "127.0.0.1", SshAuth::Agent);
    (p.user, p.port) = (Some("tester".into()), Some(32768));
    let mut place = &mut p;
    for n in 1..=jumps {
        let mut j = SshProfile::new(format!("gw{n}"), format!("gw{n}.example"), SshAuth::Agent);
        j.user = Some("me".into());
        place = &mut **place.jump.insert(Box::new(j));
    }
    profile::hop_names(&SshConfig::default(), &SshEnv::isolated(Path::new("/nonexistent")), &p)
}

/// B4, Q11, Q24: ssh's own words give the stage that failed, and the error is the variant the
/// built-in client fails with at that stage, so that callers match one set. Its texts for an
/// unknown key in batch mode, a changed key and a jump host's key are a host key it did not
/// accept, in its words; a refused login names the hop that refused it and the methods its
/// server takes; a name it cannot resolve, a channel the SSH host or a jump host could not open
/// and an SSH host it cannot reach name the host and ssh's reason; anything else is the
/// session's, in ssh's words. Before, all of them were one `SshError::System` beside these.
#[test]
fn the_system_ssh_fails_as_the_built_in_client_does() {
    let hops = hops_behind(1);
    let (ssh_host, gw) = ("tester@127.0.0.1:32768 via gw1", "me@gw1.example:22");
    let (logged_in, not_yet) = (Progress { authenticated: true, open: false }, Progress::default());
    let host_key = |reason: &str| SshError::from(HostKeyError::Unverified { ssh_host: ssh_host.into(), reason: reason.into() });
    let auth = |ssh_host: &str, methods: &[&str], said: &str| SshError::Auth {
        ssh_host: ssh_host.into(),
        tried: vec![TRIED.into()],
        server_methods: methods.iter().map(|m| (*m).to_owned()).collect(),
        detail: Some(said.into()),
    };
    let unknown = "No ED25519 host key is known for [127.0.0.1]:32768 and you have requested strict \
                   checking.\nHost key verification failed.";
    let changed = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                   @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                   Host key for [127.0.0.1]:32768 has changed and you have requested strict \
                   checking.\nHost key verification failed.";
    let jumps_key = "Host key verification failed.\nConnection closed by UNKNOWN port 65535";
    let denied = "tester@127.0.0.1: Permission denied (publickey).";
    let denied_at_gw = "me@gw1.example: Permission denied (publickey,password).\nConnection closed by UNKNOWN port 65535";
    let too_many = "Received disconnect from 10.0.0.1 port 22:2: Too many authentication failures";
    let refused = "channel 0: open failed: connect failed: Connection refused\nstdio forwarding failed";
    let reset = "kex_exchange_identification: read: Connection reset by peer";
    // A channel that could not connect names what was not reached: the target from the SSH
    // host, the SSH host's profile from its jump host.
    let channel = |ssh_host: &str, target: &str, unreached: Unreached| SshError::Channel {
        ssh_host: ssh_host.into(),
        target: target.into(),
        reason: "connect failed: Connection refused".into(),
        unreached: Some(unreached),
    };
    for (messages, progress, expected) in [
        (unknown, not_yet, host_key(unknown)),
        (changed, not_yet, host_key(changed)),
        (jumps_key, not_yet, host_key(jumps_key)),
        (denied, logged_in, auth(ssh_host, &["publickey"], denied)),
        (denied_at_gw, not_yet, auth(gw, &["publickey", "password"], denied_at_gw)),
        (too_many, not_yet, auth(ssh_host, &[], too_many)),
        (
            "ssh: Could not resolve hostname nowhere.invalid: Name or service not known",
            not_yet,
            SshError::Dns { host: "nowhere.invalid".into(), reason: "Name or service not known".into() },
        ),
        (refused, logged_in, channel(ssh_host, "db:5432", Unreached::Target)),
        (refused, not_yet, channel(gw, "127.0.0.1:32768", Unreached::Ssh("t".into()))),
        (
            "channel 0: open failed: administratively prohibited: open failed\nstdio forwarding failed",
            logged_in,
            SshError::Channel {
                ssh_host: ssh_host.into(),
                target: "db:5432".into(),
                reason: "administratively prohibited: open failed".into(),
                unreached: None,
            },
        ),
        (
            "ssh: connect to host 10.9.9.9 port 22: Connection timed out",
            not_yet,
            SshError::Tcp { host: "10.9.9.9".into(), port: 22, reason: "Connection timed out".into(), profile: "t".into(), cause: Some(Cause::NoAnswer) },
        ),
        (reset, not_yet, SshError::Session { ssh_host: ssh_host.into(), reason: reset.into() }),
    ] {
        assert_eq!(failure(&hops, "db:5432", messages.to_owned(), progress), expected, "{messages}");
    }

    // A jump host's refused channel is the nearest jump host's when there are several, and the
    // reason says that ssh does not tell which one it was. Without a jump host this crate knows
    // of (a ProxyCommand), the channel cannot be named: it is the session's, in ssh's words.
    let e = failure(&hops_behind(2), "db:5432", refused.to_owned(), not_yet);
    let reason = "connect failed: Connection refused (from this jump host or one before it: ssh does not say which)";
    assert_eq!(
        e,
        SshError::Channel {
            ssh_host: "me@gw1.example:22 via gw2".into(),
            target: "127.0.0.1:32768".into(),
            reason: reason.into(),
            unreached: Some(Unreached::Ssh("t".into()))
        }
    );
    let e = failure(&hops_behind(0), "db:5432", refused.to_owned(), not_yet);
    assert_eq!(e, SshError::Session { ssh_host: "tester@127.0.0.1:32768".into(), reason: refused.into() });

    // The texts as the user reads them: the stage, the host, then ssh's words or its reason.
    let text = |messages: &str, progress| failure(&hops, "db:5432", messages.to_owned(), progress).to_string();
    assert_eq!(
        text(denied, logged_in),
        "SSH authentication as tester@127.0.0.1:32768 via gw1 failed: tester@127.0.0.1: Permission \
         denied (publickey). Tried: what the system ssh's settings give it (in batch mode: no \
         password, no questions). The server accepts: publickey."
    );
    assert_eq!(text(unknown, not_yet), format!("Host key: the system ssh to tester@127.0.0.1:32768 via gw1 did not accept a host key: {unknown}"));
    assert_eq!(text(refused, not_yet), "Channel to 127.0.0.1:32768 through SSH host me@gw1.example:22: connect failed: Connection refused");
    assert_eq!(text(reset, not_yet), format!("SSH session with tester@127.0.0.1:32768 via gw1: {reset}"));
}

/// B45: a path is one quoted ssh_config argument, `%` doubled; `${` cannot be written.
#[test]
fn config_values_are_quoted() {
    assert_eq!(config_value(Path::new("/home/a b/known_hosts"), Syntax::CURRENT).unwrap(), "\"/home/a b/known_hosts\"");
    assert_eq!(config_value(Path::new("/x/100%/a\"b\\c"), Syntax::CURRENT).unwrap(), "\"/x/100%%/a\\\"b\\\\c\"");
    assert!(config_value(Path::new("/x/${HOME}/k"), Syntax::CURRENT).is_err());
    assert!(shell_plain("/run/user/1000/kvero/ssh-1-0.conf"));
    assert!(!shell_plain("/home/a b/.cache/run/ssh-1-0.conf"));
    assert!(!shell_plain("/x/100%/ssh-1-0.conf"));
}

/// A `%` in the user's ssh_config path reaches `Include` as the glob set `[%%]`, which OpenSSH
/// reads as one `%` whether it expands `%` tokens there (9.9 and later: `[%]`) or not (before:
/// `%` twice in a set). It was `%%`, which OpenSSH 8.9 took as two, so that it dropped the
/// user's config without a word: checked with `ssh -G` in an Ubuntu 22.04 container, where
/// `%%` gave the default port, and `[%%]` the config's port and not its sibling's. OpenSSH 10.6
/// reads `[%%]` as one `%` too ([`the_users_config_is_included_whatever_its_path_holds`]), and
/// a lone `%` ends it. Glob characters stay escaped next to it.
#[test]
fn a_percent_in_the_include_is_one_percent_for_every_openssh() {
    assert_eq!(include_value(Path::new("/home/a 100%/.ssh/config"), Flavor::Unix, Syntax::CURRENT).unwrap(), "\"/home/a 100[%%]/.ssh/config\"");
    assert_eq!(include_value(Path::new("/x/%d%%/c"), Flavor::Unix, Syntax::CURRENT).unwrap(), "\"/x/[%%]d[%%][%%]/c\"");
    assert_eq!(include_value(Path::new("/x/a[1]*%/c"), Flavor::Unix, Syntax::CURRENT).unwrap(), "\"/x/a\\\\[1\\\\]\\\\*[%%]/c\"");
}

/// Windows' ssh turns each `\` of an `Include` into `/` before its glob, so there the path is
/// written with `/`, and its glob characters as sets of themselves instead of escaped with a
/// `\`, which would have become a `/`. A `%` is `[%%]` as on Unix.
#[test]
fn an_include_for_windows_has_no_backslash() {
    let include = |p: &str| include_value(Path::new(p), Flavor::Windows, Syntax::CURRENT).unwrap();
    assert_eq!(include(r"C:\Users\me\.ssh\config"), "\"C:/Users/me/.ssh/config\"");
    assert_eq!(include(r"C:\Users\a b [1] 100%d\.ssh\config"), "\"C:/Users/a b [[]1] 100[%%]d/.ssh/config\"");
    assert_eq!(include("C:/x/*?/c"), "\"C:/x/[*][?]/c\"");
}

/// A jump host's ssh is started with the forward's config path written unquoted into a
/// command: through the shell on Unix, split as Windows programs split their command line on
/// Windows, where `\` is plain and a space parts the path. `%` is a token on both. The short
/// name of a profile folder with a space (`JANEDO~1`) fits on Windows.
#[test]
fn the_config_path_fits_the_jump_hosts_command() {
    assert!(command_plain("/run/user/1000/kvero/ssh-1-0.conf", Flavor::Unix));
    assert!(!command_plain(r"C:\Users\me\AppData\Local\kvero\run\ssh-1-0.conf", Flavor::Unix));
    assert!(command_plain(r"C:\Users\me\AppData\Local\kvero\run\ssh-1-0.conf", Flavor::Windows));
    assert!(command_plain(r"C:\Users\JANEDO~1\AppData\Local\kvero\run\ssh-1-0.conf", Flavor::Windows));
    assert!(!command_plain("/home/JANEDO~1/run/ssh-1-0.conf", Flavor::Unix));
    assert!(command_plain(r"\\server\share\run\ssh-1-0.conf", Flavor::Windows));
    for bad in [r"C:\Users\John Smith\run\ssh-1-0.conf", r"C:\x\100%\ssh-1-0.conf", r#"C:\a"b\ssh-1-0.conf"#, ""] {
        assert!(!command_plain(bad, Flavor::Windows), "{bad}");
    }
}

/// Windows' ssh has no ControlMaster, so its config gives every host none, ahead of a user's
/// ssh_config shared with Unix; the portable OpenSSH's config leaves the user's in place.
#[test]
fn windows_ssh_gets_no_control_master() {
    let env = SshEnv::isolated(Path::new("/nonexistent"));
    let profile = SshProfile::new("t", "db.example", SshAuth::Agent);
    let windows = forward_config_for(&env, &profile, Flavor::Windows, Syntax::CURRENT).unwrap();
    let head = windows.split("Host ").next().unwrap();
    assert!(head.contains("ControlMaster no\nControlPath none\n"), "{windows}");
    let unix = forward_config_for(&env, &profile, Flavor::Unix, Syntax::CURRENT).unwrap();
    assert!(!unix.contains("Control"), "{unix}");
}

/// The profile's key file reaches the forward's ssh as an `IdentityFile` option, written as in a
/// config file with its `%` doubled, and never as `-i`: ssh expands the tokens of an `-i` path
/// too, so `%d` in it became the home folder (seen against the rig's sshd, in
/// `system_ssh_reads_the_users_config_whatever_its_path_holds`).
#[test]
fn the_key_file_is_an_identity_file_option() {
    let key = Path::new("/keys/a 100%d/id");
    let profile = SshProfile::new("t", "db.example", SshAuth::KeyFile { path: key.to_owned(), passphrase: None });
    let cmd =
        command(&SshEnv::isolated(Path::new("/x")), Path::new("/run/f.conf"), &profile, "db:5432", None, Some(config_value(key, Syntax::CURRENT).unwrap()));
    let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(args.windows(4).any(|w| w == ["-o", "IdentityFile \"/keys/a 100%%d/id\"", "-o", "IdentitiesOnly=yes"]), "{args:?}");
    assert!(!args.iter().any(|a| a == "-i"), "{args:?}");
}

/// What `ssh -G` makes of `host` with `file` as its only config: the options the system
/// ssh would use, printed without connecting or reading any key. The agent is switched
/// off on the command line as well, and the configs the tests write name only their own
/// temp files, so no run touches the user's keys, agent or known_hosts. `None` without
/// an `ssh`.
fn ssh_g(file: &Path, host: &str) -> Option<Vec<String>> {
    let out = std::process::Command::new("ssh")
        .arg("-G")
        .arg("-F")
        .arg(file)
        .args(["-o", "IdentityAgent=none"])
        .arg(host)
        .stdin(Stdio::null())
        .env_remove("SSH_AUTH_SOCK")
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect())
}

/// The test's options for every host, last in its user ssh_config: keys only from the
/// temp folder, and no agent. The throwaway key is written, so that the file named exists
/// and no ssh could fall back to the user's own keys.
fn test_only_keys(dir: &Path) -> String {
    let key_path = dir.join("throwaway key");
    if !key_path.exists() {
        crate::testing::write_key(&key_path, 3);
    }
    format!("Host *\n  IdentitiesOnly yes\n  IdentityAgent none\n  IdentityFile \"{}\"\n", key_path.display())
}

/// An `SshEnv` whose ssh_config is `user_config`, with known_hosts next to it.
fn env_with(user_config: PathBuf) -> SshEnv {
    let dir = user_config.parent().unwrap_or(Path::new("/")).to_owned();
    SshEnv { ssh_config: Some(user_config), local_user: "local".into(), ..SshEnv::isolated(&dir) }
}

/// R12: the user's ssh_config is included as just that file, whatever glob characters
/// its path holds. `[1]` and `\` used to match nothing, so the user's config was dropped
/// without a word; `*` and `?` pulled in a sibling folder's config, which sorts first
/// here. A `%` is a `%`, also where it would make a token (`%d`, `%u`, `%%`), and none matches
/// a sibling either. Checked with `ssh -G`; skipped without an `ssh`.
#[test]
fn the_users_config_is_included_whatever_its_path_holds() {
    let dir = tempfile::tempdir().unwrap();
    let mut cases = vec![("a[1]", Some("a1")), ("e 100%", Some("e 100!")), ("f%d %u", None), ("g%%", Some("g!!"))];
    // A backslash is a folder separator on Windows, and `*` and `?` are not allowed in a
    // file name there.
    if cfg!(unix) {
        cases.extend([("b\\x", None), ("c*", Some("c!")), ("d?", Some("d!")), ("h [1]* ?%", None)]);
    } else {
        cases.push(("h [1] %", None));
    }
    for (n, (name, sibling)) in cases.into_iter().enumerate() {
        let port = 1000 + n;
        let write = |folder: &str, port: usize| {
            let d = dir.path().join(folder);
            std::fs::create_dir_all(&d).unwrap();
            let config = d.join("config");
            std::fs::write(&config, format!("Host *\n  Port {port}\n{}", test_only_keys(dir.path()))).unwrap();
            config
        };
        let user_config = write(name, port);
        if let Some(s) = sibling {
            write(s, 1999);
        }
        let target = SshProfile::new("t", "db.example", SshAuth::Agent);
        let text = forward_config(&env_with(user_config), &target, system_syntax()).unwrap();
        let file = dir.path().join(format!("forward-{n}.conf"));
        std::fs::write(&file, &text).unwrap();
        let Some(opts) = ssh_g(&file, "db.example") else {
            eprintln!("no ssh to compare with");
            return;
        };
        let want = format!("port {port}");
        assert!(opts.contains(&want), "{name}: {want} missing in {opts:#?}\n{text}");
    }
}

/// R12: a path that is not UTF-8 cannot be written into the config as itself, so it is
/// refused with a clear error instead of being changed into another path.
#[cfg(unix)]
#[test]
fn non_utf8_paths_are_refused() {
    // SAFETY: on Unix an OsStr's encoded bytes are the raw bytes, and any bytes are valid.
    let raw = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(b"/x/\xff/config") };
    let path = Path::new(raw);
    let e = config_value(path, Syntax::CURRENT).unwrap_err();
    assert!(e.contains("UTF-8"), "{e}");
    let env = env_with(PathBuf::from("/x/config"));
    let mut target = SshProfile::new("t", "db.example", SshAuth::Agent);
    target.jump = Some(Box::new(SshProfile::new("j", "gw.example", SshAuth::KeyFile { path: path.to_owned(), passphrase: None })));
    assert!(forward_config(&env, &target, system_syntax()).unwrap_err().contains("UTF-8"));
}

/// A config file left by a process that has ended (a crash, or a kill before the forward
/// came up) is removed when the next one is written; a running process's file and other
/// files stay.
#[test]
fn stale_forward_configs_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let dead = dir.path().join("ssh-4294967295-0.conf");
    let live = dir.path().join(format!("ssh-{}-999.conf", std::process::id()));
    let other = dir.path().join("ssh-notapid-0.conf");
    for f in [&dead, &live, &other] {
        std::fs::write(f, "Host *\n").unwrap();
    }
    let config = TempConfig::create_in(dir.path(), "BatchMode yes\n").unwrap();
    assert!(!dead.exists(), "the ended process's config was left");
    assert!(live.exists() && other.exists());
    assert_eq!(std::fs::read_to_string(&config.path).unwrap(), "BatchMode yes\n");
    // For the user alone: mode 0600 on Unix, a DACL of the user's alone on Windows.
    if let Some(m) = kvero_platform::paths::mode(&config.path) {
        assert_eq!(m, 0o600);
    }
    if !kvero_testkit::skip_under_wine("Wine keeps no DACL of a file, it shows one made up from the Unix mode") {
        assert_eq!(kvero_platform::paths::is_private(&config.path), Some(true));
    }
    let path = config.path.clone();
    drop(config);
    assert!(!path.exists());
}

/// B44: the config gives every host, jump hosts included, BatchMode, the `INFO` log level and
/// our known_hosts, and a jump host its profile's key, ahead of the user's ssh_config, which still
/// applies after them. A `UserKnownHostsFile` of the user's ssh_config is kept, as the
/// built-in client keeps it (L5). Checked with `ssh -G` reading the generated file;
/// skipped without an `ssh`.
#[test]
fn jump_hosts_get_our_options_through_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let user_dir = dir.path().join("my ssh");
    std::fs::create_dir_all(&user_dir).unwrap();
    let user_config = user_dir.join("config");
    std::fs::write(
        &user_config,
        format!(
            "Host gw.example\n  Port 2222\n  User fromcfg\n  BatchMode no\n  LogLevel DEBUG3\n  \
             UserKnownHostsFile /elsewhere\nHost *\n  ServerAliveInterval 99\n  ControlMaster auto\n{}",
            test_only_keys(dir.path())
        ),
    )
    .unwrap();
    let known_hosts = user_dir.join("known hosts");
    let env = SshEnv { ssh_config: Some(user_config), known_hosts: known_hosts.clone(), local_user: "local".into(), ..SshEnv::isolated(&user_dir) };
    let jump_key = user_dir.join("jump key");
    let mut first = SshProfile::new("first", "first.example", SshAuth::Agent);
    first.user = Some("me".into());
    let mut gw = SshProfile::new("gw", "gw.example", SshAuth::KeyFile { path: jump_key.clone(), passphrase: None });
    gw.jump = Some(Box::new(first));
    let mut target = SshProfile::new("t", "db.example", SshAuth::Agent);
    target.jump = Some(Box::new(gw));
    let text = forward_config(&env, &target, system_syntax()).unwrap();
    let file = dir.path().join("forward.conf");
    std::fs::write(&file, &text).unwrap();

    let g = |host: &str| ssh_g(&file, host);
    let Some(gw_opts) = g("gw.example") else {
        eprintln!("no ssh to compare with");
        return;
    };
    let has = |opts: &[String], line: &str| opts.iter().any(|l| l == line);
    let kh = format!("userknownhostsfile {}", known_hosts.display());
    for line in [
        "batchmode yes",
        // A jump host's ssh never says what only the forward's own ssh is to say.
        "loglevel INFO",
        // The user's own known_hosts file for the host, as the built-in client has it
        // (L5); other hosts get ours.
        "userknownhostsfile /elsewhere",
        &format!("identityfile {}", jump_key.display()),
        "identitiesonly yes",
        "serveraliveinterval 30",
        // The user's own settings for the host still apply.
        "port 2222",
        "user fromcfg",
        // Windows' ssh has no ControlMaster; elsewhere the user's stays.
        if cfg!(windows) { "controlmaster false" } else { "controlmaster auto" },
    ] {
        assert!(has(&gw_opts, line), "{line} missing in {gw_opts:#?}\n{text}");
    }
    let first_opts = g("first.example").unwrap();
    assert!(has(&first_opts, "batchmode yes") && has(&first_opts, &kh), "{first_opts:#?}");
    // The jump key is given to its own host only.
    let jump_line = format!("identityfile {}", jump_key.display());
    assert!(!has(&first_opts, &jump_line), "{first_opts:#?}");
    let target_opts = g("db.example").unwrap();
    assert!(has(&target_opts, "batchmode yes") && has(&target_opts, &kh));
    // No host would reach for a key or agent outside the test's folder.
    for opts in [&gw_opts, &first_opts, &target_opts] {
        for l in opts {
            if let Some(f) = l.strip_prefix("identityfile ") {
                assert!(f.starts_with(&*dir.path().to_string_lossy()), "{l}");
            }
        }
        assert!(has(opts, "identityagent none"), "{opts:#?}");
    }

    // A jump host that logs in with a password cannot be reached by the system ssh.
    let mut pw = SshProfile::new("pw", "pw.example", SshAuth::Password { password: None });
    pw.port = Some(22);
    target.jump = Some(Box::new(pw));
    assert!(forward_config(&env, &target, system_syntax()).unwrap_err().contains("password"));
}

/// B33: the system ssh checks host keys against the files the built-in client checks: the
/// `UserKnownHostsFile` and `GlobalKnownHostsFile` the user's ssh_config names for the host,
/// else our known_hosts and the machine's files of the environment (on a real system
/// `/etc/ssh/ssh_known_hosts` and `ssh_known_hosts2`), or no machine file when the environment
/// has none, as a test's has. Before, the forward said `GlobalKnownHostsFile none` for every
/// host the user's ssh_config named none for, so a key an administrator put in
/// `/etc/ssh/ssh_known_hosts` was unknown to both backends, and an `@revoked` line there was
/// not seen. A path with a `%` reaches ssh as itself: ssh expands no tokens in
/// `GlobalKnownHostsFile`. Checked with `ssh -G` reading the generated file; skipped without
/// an `ssh`.
#[test]
fn both_backends_check_the_same_known_hosts_files() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let user_config = dir.path().join("config");
    std::fs::write(
        &user_config,
        format!(
            "Host global.example\n  GlobalKnownHostsFile {d}/global_a {d}/global_b\n\
             Host off.example\n  GlobalKnownHostsFile none\n\
             Host user.example\n  UserKnownHostsFile {d}/mine\n{}",
            test_only_keys(dir.path())
        ),
    )
    .unwrap();
    let machine = vec![dir.path().join("machine"), dir.path().join("100%machine")];
    let cfg = crate::config::SshConfig::load(&user_config, &env_with(user_config.clone())).unwrap();
    let file = dir.path().join("forward.conf");
    let as_option = |files: &[PathBuf]| -> String {
        if files.is_empty() { "none".to_owned() } else { files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(" ") }
    };
    for global_known_hosts in [machine.clone(), Vec::new()] {
        let env = SshEnv { global_known_hosts, ..env_with(user_config.clone()) };
        for host in ["plain.example", "global.example", "off.example", "user.example"] {
            let profile = SshProfile::new("t", host, SshAuth::Agent);
            std::fs::write(&file, forward_config(&env, &profile, system_syntax()).unwrap()).unwrap();
            let Some(opts) = ssh_g(&file, host) else {
                eprintln!("no ssh to compare with");
                return;
            };
            let theirs = |option: &str| {
                let prefix = format!("{option} ");
                opts.iter().find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
            };
            let ours = crate::profile::resolve(&cfg, &env, &profile).unwrap().known_hosts;
            assert_eq!(theirs("globalknownhostsfile"), Some(as_option(&ours.global)), "{host}");
            assert_eq!(theirs("userknownhostsfile"), Some(as_option(&ours.user)), "{host}");
            if host != "global.example" && host != "off.example" {
                assert_eq!(ours.global, env.global_known_hosts, "{host}");
            }
        }
    }
}

/// The syntax of the machine's `ssh` ([`Syntax`]), for the tests that read the forward's config
/// with `ssh -G`; [`Syntax::CURRENT`] without an `ssh`.
fn system_syntax() -> Syntax {
    let out = std::process::Command::new("ssh").arg("-V").stdin(Stdio::null()).output();
    Syntax::of(out.ok().and_then(|o| parse_version(&String::from_utf8_lossy(&o.stderr))))
}

/// `ssh -V` as OpenSSH prints it on Linux distributions and as Windows' port prints it.
#[test]
fn the_version_is_read_from_ssh_v() {
    assert_eq!(parse_version("OpenSSH_9.6p1 Ubuntu-3ubuntu13.5, OpenSSL 3.0.13 30 Jan 2024"), Some((9, 6)));
    assert_eq!(parse_version("OpenSSH_10.2p1, OpenSSL 3.6.0 1 Oct 2025\n"), Some((10, 2)));
    assert_eq!(parse_version("OpenSSH_7.4p1, OpenSSL 1.0.2k-fips  26 Jan 2017"), Some((7, 4)));
    assert_eq!(parse_version("OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2"), Some((8, 1)));
    assert_eq!(parse_version("OpenSSH_for_Windows_9.5p1, LibreSSL 3.8.2"), Some((9, 5)));
    assert_eq!(parse_version("OpenSSH_8.4"), Some((8, 4)));
    assert_eq!(parse_version("Dropbear v2022.83"), None);
    assert_eq!(parse_version(""), None);
    assert_eq!(parse_version(crate::testing::STAND_IN_VERSION), Some((10, 2)));
}

/// `UserKnownHostsFile` expands `%` tokens from OpenSSH 8.4 on, and a quoted argument takes `\`
/// escapes from 8.7 on. An ssh whose version cannot be told is taken for a current one.
#[test]
fn the_syntax_follows_the_openssh_version() {
    let tokens_escapes = |v| {
        let s = Syntax::of(v);
        (s.known_hosts_tokens, s.quote_escapes)
    };
    assert_eq!(tokens_escapes(Some((7, 4))), (false, false));
    assert_eq!(tokens_escapes(Some((8, 3))), (false, false));
    assert_eq!(tokens_escapes(Some((8, 4))), (true, false));
    assert_eq!(tokens_escapes(Some((8, 6))), (true, false));
    assert_eq!(tokens_escapes(Some((8, 7))), (true, true));
    assert_eq!(tokens_escapes(Some((10, 2))), (true, true));
    assert_eq!(Syntax::of(None), Syntax::CURRENT);
    assert_eq!(Syntax::of(Some((8, 3))), Syntax::OLDEST);
}

/// The forward's config names the user's known_hosts file as each OpenSSH reads it: a `%` doubled
/// only where `UserKnownHostsFile` expands tokens (8.4 on; before, `%%` was another file), and
/// a `\` escaped only where quotes take escapes (8.7 on; before, `\\` was two). That holds for
/// Windows' ssh too, whose 8.1 Windows 10 installs: its paths are full of `\`. A `"` cannot be
/// written for an ssh before 8.7. `GlobalKnownHostsFile` expands no tokens in any version.
#[test]
fn the_known_hosts_path_is_written_for_the_ssh_version() {
    let profile = SshProfile::new("t", "db.example", SshAuth::Agent);
    let user_file = |known_hosts: &str, flavor: Flavor, version: (u32, u32)| -> Result<String, String> {
        let env =
            SshEnv { known_hosts: PathBuf::from(known_hosts), global_known_hosts: vec![PathBuf::from("/etc/100%/g")], ..SshEnv::isolated(Path::new("/x")) };
        let text = forward_config_for(&env, &profile, flavor, Syntax::of(Some(version)))?;
        assert!(text.contains("GlobalKnownHostsFile \"/etc/100%/g\"\n"), "{text}");
        Ok(text.lines().find_map(|l| l.strip_prefix("UserKnownHostsFile ")).unwrap().to_owned())
    };
    let unix = "/home/a 100%d/.ssh/known_hosts";
    assert_eq!(user_file(unix, Flavor::Unix, (8, 2)).unwrap(), "\"/home/a 100%d/.ssh/known_hosts\"");
    assert_eq!(user_file(unix, Flavor::Unix, (8, 4)).unwrap(), "\"/home/a 100%%d/.ssh/known_hosts\"");
    assert_eq!(user_file(unix, Flavor::Unix, (10, 2)).unwrap(), "\"/home/a 100%%d/.ssh/known_hosts\"");
    assert_eq!(user_file(r"/home/a\b/kh", Flavor::Unix, (8, 6)).unwrap(), r#""/home/a\b/kh""#);
    assert_eq!(user_file(r"/home/a\b/kh", Flavor::Unix, (8, 7)).unwrap(), r#""/home/a\\b/kh""#);
    assert!(user_file(r#"/home/a"b/kh"#, Flavor::Unix, (8, 6)).unwrap_err().contains("before OpenSSH 8.7"));
    assert_eq!(user_file(r#"/home/a"b/kh"#, Flavor::Unix, (9, 0)).unwrap(), r#""/home/a\"b/kh""#);

    let windows = r"C:\Users\Jo 100%\.ssh\known_hosts";
    assert_eq!(user_file(windows, Flavor::Windows, (8, 1)).unwrap(), r#""C:\Users\Jo 100%\.ssh\known_hosts""#);
    assert_eq!(user_file(windows, Flavor::Windows, (8, 6)).unwrap(), r#""C:\Users\Jo 100%%\.ssh\known_hosts""#);
    assert_eq!(user_file(windows, Flavor::Windows, (9, 5)).unwrap(), r#""C:\\Users\\Jo 100%%\\.ssh\\known_hosts""#);
}

/// The key file's `IdentityFile` and the `Include` of the user's config are written in the
/// version's quoting too; `%` is doubled in `IdentityFile` for every version, which has
/// always expanded tokens, and an `Include`'s `[%%]` is one `%` for every version.
#[test]
fn other_paths_are_quoted_for_the_ssh_version() {
    let old = Syntax::of(Some((8, 1)));
    assert_eq!(config_value(Path::new(r"C:\keys\100%\id"), old).unwrap(), r#""C:\keys\100%%\id""#);
    assert_eq!(config_value(Path::new(r"C:\keys\100%\id"), Syntax::CURRENT).unwrap(), r#""C:\\keys\\100%%\\id""#);
    assert_eq!(include_value(Path::new("/x/a[1]*%/c"), Flavor::Unix, old).unwrap(), r#""/x/a\[1\]\*[%%]/c""#);
    assert_eq!(include_value(Path::new(r"C:\Users\me\.ssh\config"), Flavor::Windows, old).unwrap(), "\"C:/Users/me/.ssh/config\"");
}

/// The system ssh is asked for its version only when the forward's config or key option depend
/// on it, and then it is: a stand-in saying OpenSSH 8.2 gets its known_hosts path with one `%`.
/// A program that says no OpenSSH version is taken for a current one.
#[tokio::test(flavor = "current_thread")]
async fn the_version_is_asked_for_only_when_it_matters() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("asked");
    let old = crate::testing::fake_program_with_version(
        dir.path(),
        "old-ssh",
        "OpenSSH_8.2p1 Ubuntu-4ubuntu0.11, OpenSSL 1.1.1f",
        &[Step::WriteArgs(marker.clone())],
    );
    let profile = SshProfile::new("t", "db.example", SshAuth::Agent);
    let plain = SshEnv { ssh_program: old.clone(), known_hosts: dir.path().join("known_hosts"), ..SshEnv::isolated(dir.path()) };
    // On Windows every path has a `\`, so there the version is always asked for.
    if cfg!(unix) {
        assert_eq!(syntax_for(&plain, &profile).await, Syntax::CURRENT);
    }
    let percent = SshEnv { known_hosts: dir.path().join("100%/known_hosts"), ..plain.clone() };
    assert_eq!(syntax_for(&percent, &profile).await, Syntax::of(Some((8, 2))));
    let text = forward_config(&percent, &profile, syntax_for(&percent, &profile).await).unwrap();
    assert!(text.contains(&format!("UserKnownHostsFile \"{}\"\n", percent.known_hosts.display())), "{text}");
    // `-V` was answered without the steps.
    assert!(!marker.exists());

    let other = crate::testing::fake_program_with_version(dir.path(), "other-ssh", "Dropbear v2022.83", &[]);
    let env = SshEnv { ssh_program: other, ..percent };
    assert_eq!(syntax_for(&env, &profile).await, Syntax::CURRENT);
}

/// A `%` in the user's known_hosts path reaches the machine's `ssh` as itself, read with
/// `ssh -G`; skipped without an `ssh`.
#[test]
fn the_machines_ssh_reads_a_percent_in_known_hosts_as_itself() {
    let dir = tempfile::tempdir().unwrap();
    let user_config = dir.path().join("config");
    std::fs::write(&user_config, test_only_keys(dir.path())).unwrap();
    let env = SshEnv { known_hosts: dir.path().join("a 100%d %%/known_hosts"), ..env_with(user_config) };
    let file = dir.path().join("forward.conf");
    std::fs::write(&file, forward_config(&env, &SshProfile::new("t", "db.example", SshAuth::Agent), system_syntax()).unwrap()).unwrap();
    let Some(opts) = ssh_g(&file, "db.example") else {
        eprintln!("no ssh to compare with");
        return;
    };
    let theirs = opts.iter().find_map(|l| l.strip_prefix("userknownhostsfile ")).map(str::to_owned);
    assert_eq!(theirs, Some(env.known_hosts.display().to_string()));
}

/// A stand-in for `ssh` that does `steps` ([`crate::testing::fake_program`]), and the
/// environment and profile to start it with: no ssh_config, no agent, a connect timeout of half
/// a second, or longer under Wine, which takes its time to start a program.
fn stand_in(dir: &Path, steps: &[Step]) -> (SshEnv, SshOptions, SshProfile) {
    let env = SshEnv { ssh_program: crate::testing::fake_program(dir, "ssh", steps), ..SshEnv::isolated(dir) };
    let opts = SshOptions { connect_timeout: stand_in_timeout(), ..SshOptions::default() };
    let mut profile = SshProfile::new("sys", "ssh-host.example", SshAuth::Agent);
    profile.user = Some("me".into());
    profile.via = Via::System;
    (env, opts, profile)
}

/// The connect timeout of a stand-in: half a second, as a stand-in starts at once; under Wine,
/// where starting a program takes a good part of a second, five.
fn stand_in_timeout() -> Duration {
    if kvero_testkit::under_wine() { Duration::from_secs(5) } else { Duration::from_millis(500) }
}

/// [`start`] for a stand-in, without an ssh_config.
async fn start_stand_in(env: &SshEnv, opts: &SshOptions, profile: &SshProfile, host: &str, port: u16) -> Result<SystemStream, SshError> {
    start(env, opts, &SshConfig::default(), profile, host, port).await
}

/// What OpenSSH 10 says at the forward's log level once it is logged in, and once its channel
/// to the target is open, as the stand-ins say it.
fn logged_in() -> [Step; 2] {
    [say("debug1: Authentication succeeded (publickey)."), say("Authenticated to ssh-host.example ([10.0.0.1]:22) using \"publickey\".")]
}

fn open() -> Step {
    say("debug2: channel 0: open confirm rwindow 2097152 rmax 32768")
}

/// `parts` one after the other.
fn steps<const N: usize>(parts: [&[Step]; N]) -> Vec<Step> {
    parts.concat()
}

/// The files left in `dir`.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

/// Q24: the stream is ssh's stdin and stdout, ready once ssh says its channel is open. What is
/// written reaches the target, and a shutdown ends ssh's input, as a TCP shutdown ends the
/// connection's, while the target's answer still arrives. The forward's config is gone once
/// the channel is open.
#[tokio::test(flavor = "current_thread")]
async fn the_stream_is_the_standard_streams_of_ssh() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    // This target counts what it got once its input ends.
    let (env, opts, profile) = stand_in(dir.path(), &steps([&logged_in(), &[open(), Step::CountInput]]));
    let mut s = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.unwrap();
    assert!(files_in(&env.run_dir).is_empty(), "the forward's config stays while it runs: {:?}", files_in(&env.run_dir));
    s.write_all(b"12345").await.unwrap();
    s.shutdown().await.unwrap();
    assert!(s.write_all(b"more").await.is_err(), "a write after the shutdown went through");
    let mut back = String::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut back)).await.unwrap().unwrap();
    assert_eq!(back.trim(), "5");
}

/// The forward's config is written to the runtime folder of the environment
/// ([`SshEnv::run_dir`]), which ssh is told with `-F`: a test's own folder, never the user's
/// session runtime folder. Before, it always went to this process's runtime folder.
#[tokio::test(flavor = "current_thread")]
async fn the_forwards_config_goes_to_the_environments_runtime_folder() {
    let dir = tempfile::tempdir().unwrap();
    let args = dir.path().join("args");
    let (env, opts, profile) = stand_in(dir.path(), &steps([&[Step::WriteArgs(args.clone())], &logged_in(), &[open(), Step::CopyInput]]));
    let env = SshEnv { run_dir: dir.path().join("own-run"), ..env };
    let _stream = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.unwrap();
    let written = std::fs::read_to_string(&args).unwrap();
    let config = written.lines().skip_while(|a| *a != "-F").nth(1).map(PathBuf::from);
    assert_eq!(config.as_deref().and_then(Path::parent), Some(env.run_dir.as_path()), "{written}");
}

/// Q24: a channel the SSH host refuses is a channel error with the SSH host's reason, read from
/// what ssh says before it ends, without a probe: once ssh is logged in, it is its own channel
/// to the target. Before that, the refusal is the jump host's channel to the SSH host, named as
/// the built-in client names it. Debug lines are left out.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_channel_is_read_from_what_ssh_says() {
    let dir = tempfile::tempdir().unwrap();
    let refused = [
        say("debug1: channel 0: new stdio-forward [stdio-forward]"),
        say("channel 0: open failed: connect failed: Connection refused"),
        say("stdio forwarding failed"),
        Step::Exit(255),
    ];
    let (env, opts, profile) = stand_in(dir.path(), &steps([&logged_in(), &refused]));
    let e = start_stand_in(&env, &opts, &profile, "fe80::1", 5432).await.err().unwrap();
    assert_eq!(
        e,
        SshError::Channel {
            ssh_host: "me@ssh-host.example:22".into(),
            target: "[fe80::1]:5432".into(),
            reason: "connect failed: Connection refused".into(),
            unreached: Some(Unreached::Target)
        }
    );

    let (env, opts, mut profile) = stand_in(dir.path(), &refused);
    profile.jump = Some(Box::new(SshProfile::new("gw", "gw.example", SshAuth::Agent)));
    let e = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.err().unwrap();
    assert_eq!(
        e,
        SshError::Channel {
            ssh_host: "nobody-local@gw.example:22".into(),
            target: "ssh-host.example:22".into(),
            reason: "connect failed: Connection refused".into(),
            unreached: Some(Unreached::Ssh("sys".into()))
        }
    );
}

/// What ssh says before it ends is the reason, in the variant of the stage its words name,
/// without its debug lines; an ssh that ends without a word says how it ended. One that neither
/// opens its channel nor ends is given up after twice the connect timeout, with what it said so
/// far. No failed start leaves its config behind.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_start_says_what_ssh_said() {
    let dir = tempfile::tempdir().unwrap();
    let (env, opts, profile) = stand_in(
        dir.path(),
        &[
            say("debug1: Connecting to ssh-host.example [10.0.0.1] port 22."),
            say("No ED25519 host key is known for ssh-host.example and you have requested strict checking."),
            say("Host key verification failed."),
            Step::Exit(255),
        ],
    );
    let e = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.err().unwrap();
    assert_eq!(e.stage(), Stage::HostKey, "{e}");
    assert_eq!(
        e.to_string(),
        "Host key: the system ssh to me@ssh-host.example:22 did not accept a host key: No ED25519 \
         host key is known for ssh-host.example and you have requested strict checking.\nHost key \
         verification failed."
    );

    let (env, opts, profile) = stand_in(dir.path(), &[Step::Exit(255)]);
    let e = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Session, "{e}");
    // How the system writes an exit status.
    let status = if cfg!(windows) { "exit code: 255" } else { "exit status: 255" };
    assert_eq!(e.to_string(), format!("SSH session with me@ssh-host.example:22: the system ssh ended without a word ({status})"));

    let (env, opts, profile) = stand_in(dir.path(), &steps([&logged_in(), &[Step::Sleep(Duration::from_secs(30))]]));
    let e = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.err().unwrap();
    assert_eq!(e.stage(), Stage::Session, "{e}");
    assert_eq!(
        e.to_string(),
        format!(
            "SSH session with me@ssh-host.example:22: the system ssh did not open the channel to \
             db.example:5432 within {} s: Authenticated to ssh-host.example ([10.0.0.1]:22) using \
             \"publickey\".",
            (opts.connect_timeout * 2).as_secs()
        )
    );
    assert!(files_in(&env.run_dir).is_empty(), "a failed start left its config: {:?}", files_in(&env.run_dir));
}

/// A line of ssh's that is not UTF-8 (a path, a server's words) is read on as text, so the
/// reader neither misses the open channel nor stops draining the pipe, which would leave ssh
/// blocked on a full stderr later in a long session.
#[tokio::test(flavor = "current_thread")]
async fn lines_that_are_not_utf8_are_read_on() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let script = steps([
        &[Step::Say(b"debug1: identity file /home/\xff/id type -1".to_vec())],
        &logged_in(),
        &[open(), Step::SayTimes("debug2: channel 0: window 1998848 sent adjust 98304".into(), 2000), Step::CopyInput],
    ]);
    let (env, opts, profile) = stand_in(dir.path(), &script);
    let mut s = start_stand_in(&env, &opts, &profile, "db.example", 5432).await.unwrap();
    s.write_all(b"after the flood\n").await.unwrap();
    let mut back = [0u8; 16];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut back)).await.unwrap().unwrap();
    assert_eq!(&back, b"after the flood\n");
}

/// The channel is open once ssh says so at its debug level: through its own connection, or
/// through the `ControlMaster` connection of the user's ssh_config, which then says so to it
/// ("master session id"). Other lines say nothing about the channel; "Authenticated to" says
/// that ssh is logged in.
#[test]
fn progress_follows_what_ssh_says() {
    let lines = |ls: &[&str]| ls.iter().fold(Progress::default(), |p, l| p.after(l));
    let open = Progress { authenticated: false, open: true };
    assert_eq!(lines(&["debug2: channel 0: open confirm rwindow 2097152 rmax 32768"]), open);
    assert_eq!(lines(&["debug1: mux_client_request_stdio_fwd: master session id: 2"]), open);
    for unrelated in [
        "debug1: channel 0: new stdio-forward [stdio-forward] (inactive timeout: 0)",
        "debug1: channel_connect_stdio_fwd: db.example:5432",
        "channel 0: open confirm rwindow 0 rmax 0",
        "debug1: Authenticated to x",
    ] {
        assert_eq!(lines(&[unrelated]), Progress::default(), "{unrelated}");
    }
    let logged_in = ["Authenticated to db (via proxy) using \"publickey\".", "debug1: Entering interactive session."];
    assert_eq!(lines(&logged_in), Progress { authenticated: true, open: false });
}
