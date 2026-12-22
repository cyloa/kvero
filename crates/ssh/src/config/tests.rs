use super::*;
use std::sync::LazyLock;

const SAMPLE: &str = r#"
# global defaults come first
User fallback

Host bastion
    HostName bastion.acme.example
    Port 2222
    User jumper
    IdentityFile ~/.ssh/id_jump

Host db-*  !db-skip
  HostName=%h.internal
  ProxyJump bastion
  IdentityFile "/keys/with space"

Host *
  Port 22
  IdentityFile ~/.ssh/id_ed25519
  ProxyJump none

Match exec "false"
  HostName never.example
"#;

fn sample() -> SshConfig {
    SshConfig::parse(SAMPLE, Path::new("/nonexistent"))
}

/// The environment of the tests that need none of their own: an isolated one whose home is
/// `/home/me`.
fn env() -> &'static SshEnv {
    static ENV: LazyLock<SshEnv> = LazyLock::new(|| SshEnv::isolated(Path::new("/home/me")));
    &ENV
}

/// The tokens of a connection to `host` as `user`, in `env`, without a port or a jump host.
fn tokens<'a>(env: &'a SshEnv, host: &str, user: &str) -> Tokens<'a> {
    Tokens { env, host: host.into(), original_host: String::new(), port: 0, user: user.into(), host_key_alias: None, proxy_jump: String::new() }
}

fn tok(host: &str, user: &str) -> Tokens<'static> {
    tokens(env(), host, user)
}

#[test]
fn alias_with_explicit_settings() {
    let h = sample().resolve("bastion");
    assert_eq!(h.host_name.as_deref(), Some("bastion.acme.example"));
    assert_eq!(h.port, Some(2222));
    // A User before any Host line applies to all hosts and wins, as in OpenSSH.
    assert_eq!(h.user.as_deref(), Some("fallback"));
    assert_eq!(h.proxy_jump, None);
    assert_eq!(h.identity_files, ["~/.ssh/id_jump", "~/.ssh/id_ed25519"]);
    let paths = h.identity_paths(&tok("bastion.acme.example", "jumper")).unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].ends_with(".ssh/id_jump") && !paths[0].starts_with("~"));
    assert!(paths[1].ends_with(".ssh/id_ed25519"));
}

/// `%h` and `%r` in IdentityFile are the host connected to and the user, whichever line
/// comes first, as OpenSSH has them.
#[test]
fn identity_file_tokens_are_the_final_host_and_user() {
    for text in [
        "Host db\n    IdentityFile /keys/%h_%r\n    HostName real.example\n    User remote\n",
        "Host db\n    HostName real.example\n    User remote\n    IdentityFile /keys/%h_%r\n",
    ] {
        let h = SshConfig::parse(text, Path::new("/nonexistent")).resolve("db");
        assert_eq!(h.identity_files, ["/keys/%h_%r"]);
        assert_eq!(h.identity_paths(&tok("real.example", "remote")).unwrap(), [PathBuf::from("/keys/real.example_remote")]);
    }
    let h = SshConfig::parse("Host db\n    IdentityFile /keys/100%%_%h\n", Path::new("/")).resolve("db");
    assert_eq!(h.identity_paths(&tok("db", "me")).unwrap(), [PathBuf::from("/keys/100%_db")]);
}

/// The other IdentityFile tokens of ssh_config(5): `%d %u %l %p %n` from the report, and
/// `%i %k %j`. Without a local host name, `%l` stays.
#[test]
fn identity_file_tokens_beyond_host_and_user() {
    let h = SshConfig::parse(
        "Host db\n IdentityFile %d/.ssh/%u_%p_%n_%h\n IdentityFile /k/%i-%k-[%j]\n \
         IdentityFile /k/%l\n IdentityFile /k/%x%\n",
        Path::new("/"),
    )
    .resolve("db");
    let me = SshEnv { local_user: "me".into(), home: PathBuf::from("/home/me"), uid: Some(1000), local_host: None, ..SshEnv::isolated(Path::new("/x")) };
    let t = Tokens {
        env: &me,
        host: "db.example".into(),
        original_host: "db".into(),
        port: 2200,
        user: "remote".into(),
        host_key_alias: None,
        proxy_jump: "gw".into(),
    };
    assert_eq!(
        h.identity_paths(&t).unwrap(),
        [PathBuf::from("/home/me/.ssh/me_2200_db_db.example"), PathBuf::from("/k/1000-db-[gw]"), PathBuf::from("/k/%l"), PathBuf::from("/k/%x%"),]
    );
    let no_uid = SshEnv { uid: None, ..me.clone() };
    let t = Tokens { env: &no_uid, host_key_alias: Some("db-key".into()), proxy_jump: String::new(), ..t };
    assert_eq!(h.identity_paths(&t).unwrap()[1], PathBuf::from("/k/%i-db-key-[]"));
}

/// B43: `%l` is the local host name, `%L` its first label, and `%C` the SHA-1 of
/// `%l%h%p%r%j` in hex. The hash is the one `ssh -G` printed for these values (OpenSSH
/// 10.6, `ProxyJump ju@gw1:2201,ju2@gw2:2202`, whose `%j` is `gw2`). Before, all three
/// stayed as written, and the key was passed over without a word.
#[test]
fn identity_file_local_host_tokens() {
    let h = SshConfig::parse("Host db\n IdentityFile /k/%l_%L_%C\n", Path::new("/")).resolve("db");
    let lyra = SshEnv { local_host: Some("lyra".into()), ..SshEnv::isolated(Path::new("/x")) };
    let t = Tokens { port: 2200, proxy_jump: "gw2".into(), ..tokens(&lyra, "db.example", "remote") };
    assert_eq!(h.identity_paths(&t).unwrap(), [PathBuf::from("/k/lyra_lyra_f79782cfd4415ab6b5362df72f2b7400ecf6df0f")]);
    let lan = SshEnv { local_host: Some("box.lan.example".into()), ..lyra.clone() };
    let t = Tokens { env: &lan, ..t };
    let p = h.identity_paths(&t).unwrap()[0].to_string_lossy().into_owned();
    assert!(p.starts_with("/k/box.lan.example_box_") && p.len() == "/k/box.lan.example_box_".len() + 40, "{p}");
}

/// L5: `UserKnownHostsFile` and `GlobalKnownHostsFile` with several files, `none`, the
/// first value winning, and the user files' tokens expanded (the global ones' are not, as
/// in `ssh`).
#[test]
fn known_hosts_files() {
    let cfg = SshConfig::parse(
        "Host db\n UserKnownHostsFile /k/one \"/k/two %h\" /k/one\n GlobalKnownHostsFile /g/%h\n\
         Host off\n UserKnownHostsFile none\n GlobalKnownHostsFile None\n\
         Host *\n UserKnownHostsFile /k/later\n",
        Path::new("/"),
    );
    let t = tok("db.example", "me");
    let db = cfg.resolve("db");
    assert_eq!(db.user_known_hosts_files.as_deref(), Some(&["/k/one".to_owned(), "/k/two %h".into(), "/k/one".into()][..]));
    assert_eq!(db.user_known_hosts_paths(&t).unwrap(), Some(vec![PathBuf::from("/k/one"), PathBuf::from("/k/two db.example")]));
    assert_eq!(db.global_known_hosts_paths(env()).unwrap(), Some(vec![PathBuf::from("/g/%h")]));
    let off = cfg.resolve("off");
    assert_eq!(off.user_known_hosts_paths(&t).unwrap(), Some(Vec::new()));
    assert_eq!(off.global_known_hosts_paths(env()).unwrap(), Some(Vec::new()));
    let other = cfg.resolve("other");
    assert_eq!(other.user_known_hosts_paths(&t).unwrap(), Some(vec![PathBuf::from("/k/later")]));
    assert_eq!(other.global_known_hosts_paths(env()).unwrap(), None);
    assert_eq!(SshConfig::default().resolve("x").user_known_hosts_paths(&t).unwrap(), None);
}

/// `Host DB` and `Host db` are different blocks, as `ssh -G` reads them: `db` gets 2002
/// and `DB` 2001; `Host Web*` applies to `Webx` only.
#[test]
fn host_patterns_match_case_sensitively() {
    let cfg = SshConfig::parse("Host DB\n Port 2001\nHost db\n Port 2002\nHost Web*\n User wu\n", Path::new("/"));
    assert_eq!(cfg.resolve("db").port, Some(2002));
    assert_eq!(cfg.resolve("DB").port, Some(2001));
    assert_eq!(cfg.resolve("Db").port, None);
    assert_eq!(cfg.resolve("webx").user, None);
    assert_eq!(cfg.resolve("Webx").user.as_deref(), Some("wu"));
}

#[test]
fn wildcard_block_with_percent_h_and_quotes() {
    let h = sample().resolve("db-prod");
    assert_eq!(h.host_name.as_deref(), Some("db-prod.internal"));
    assert_eq!(h.proxy_jump.as_deref(), Some("bastion"));
    assert_eq!(h.port, Some(22));
    assert_eq!(h.identity_files[0], "/keys/with space");
}

#[test]
fn negated_pattern_and_proxyjump_none() {
    let h = sample().resolve("db-skip");
    assert_eq!(h.host_name, None);
    assert_eq!(h.proxy_jump, None);
}

/// A `Match exec` block is left out: this client runs no commands, and the options under it
/// do not keep keys out.
#[test]
fn match_exec_blocks_are_left_out() {
    let h = sample().resolve("anything");
    assert_eq!(h.host_name, None);
    assert_eq!(h.match_refusal, None);
}

/// ProxyJump and ProxyCommand: the first one met wins, as in OpenSSH.
#[test]
fn proxy_command_and_host_key_alias() {
    let cfg = SshConfig::parse(
        "Host via-cmd\n  ProxyCommand ssh -W %h:%p gw\n  ProxyJump ignored\n  HostKeyAlias Prod-DB\n\
         Host via-jump\n  ProxyJump gw\n  ProxyCommand ignored\n\
         Host none-cmd\n  ProxyCommand none\n",
        Path::new("/"),
    );
    let h = cfg.resolve("via-cmd");
    assert_eq!(h.proxy_command.as_deref(), Some("ssh -W %h:%p gw"));
    assert_eq!(h.proxy_jump, None);
    assert_eq!(h.host_key_alias.as_deref(), Some("Prod-DB"));
    let h = cfg.resolve("via-jump");
    assert_eq!(h.proxy_jump.as_deref(), Some("gw"));
    assert_eq!(h.proxy_command, None);
    assert_eq!(cfg.resolve("none-cmd"), HostConfig::default());
}

#[test]
fn aliases_leave_out_patterns() {
    assert_eq!(sample().aliases(), vec!["bastion".to_owned()]);
}

#[test]
fn include_with_glob_and_block_resume() {
    let dir = tempfile::tempdir().unwrap();
    let conf_d = dir.path().join("conf.d");
    fs::create_dir(&conf_d).unwrap();
    fs::write(conf_d.join("a.conf"), "Host alpha\n  HostName alpha.example\n").unwrap();
    fs::write(conf_d.join("b.conf"), "Host beta\n  Port 2200\n").unwrap();
    fs::write(conf_d.join("skip.txt"), "Host gamma\n").unwrap();
    fs::write(conf_d.join("cond.conf"), "Port 2300\nHost alpha\n  User fromcond\n").unwrap();
    let main = dir.path().join("config");
    fs::write(
        &main,
        "Include conf.d/*.conf\nHost beta\n  Include conf.d/cond.conf\n  User inbeta\n\
         Host *\n  User everyone\n",
    )
    .unwrap();
    let cfg = SshConfig::load(&main, env()).unwrap();
    assert_eq!(cfg.aliases(), vec!["alpha", "beta"]);
    let alpha = cfg.resolve("alpha");
    assert_eq!(alpha.host_name.as_deref(), Some("alpha.example"));
    // cond.conf was also read by the top-level glob, so its `Host alpha` applies there.
    assert_eq!(alpha.user.as_deref(), Some("fromcond"));
    // The include inside `Host beta` applies only to beta; the line after it is still
    // inside `Host beta`.
    let beta = cfg.resolve("beta");
    assert_eq!(beta.port, Some(2200));
    assert_eq!(beta.user.as_deref(), Some("inbeta"));
    assert_eq!(cfg.resolve("delta").port, Some(2300));
}

#[test]
fn self_include_terminates() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config");
    fs::write(&main, "Include config\nHost x\n").unwrap();
    let cfg = SshConfig::load(&main, env()).unwrap();
    assert_eq!(cfg.aliases(), vec!["x"]);
}

#[test]
fn missing_file_is_empty() {
    let cfg = SshConfig::load(Path::new("/nonexistent/ssh_config"), env()).unwrap();
    assert!(cfg.aliases().is_empty());
    assert_eq!(cfg.resolve("x"), HostConfig::default());
}

/// An environment with `vars` for the tests of `${…}`, and no other variable.
fn with_vars(vars: &[(&str, &str)]) -> SshEnv {
    SshEnv { vars: vars.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(), ..env().clone() }
}

/// Two variables for the tests of `${…}`, and none else.
fn vars() -> SshEnv {
    with_vars(&[("KEYS", "/vault"), ("ODD", "100%h ${KEYS}")])
}

/// B43: `${NAME}` is the variable's value in IdentityFile, UserKnownHostsFile and
/// RevokedHostKeys, around and between `%` tokens and after `~`; a `%` or `${` in a value
/// stays as it is, since `ssh` expands both in one pass. `$NAME` without braces is no
/// variable. GlobalKnownHostsFile expands none, as `ssh -G` shows. Before, `${KEYS}` stayed
/// as written and named a file nobody has.
#[test]
fn environment_variables_are_expanded_where_ssh_expands_them() {
    let cfg = SshConfig::parse(
        "Host db\n IdentityFile ${KEYS}/%h_%r\n IdentityFile $KEYS/plain\n IdentityFile /k/${ODD}\n \
         UserKnownHostsFile ${KEYS}/kh-%h\n GlobalKnownHostsFile ${KEYS}/global\n RevokedHostKeys ${KEYS}/revoked-%h\n",
        Path::new("/"),
    );
    let h = cfg.resolve("db");
    let env = vars();
    let t = tokens(&env, "db.example", "me");
    assert_eq!(h.identity_paths(&t).unwrap(), [PathBuf::from("/vault/db.example_me"), PathBuf::from("$KEYS/plain"), PathBuf::from("/k/100%h ${KEYS}")]);
    assert_eq!(h.user_known_hosts_paths(&t).unwrap(), Some(vec![PathBuf::from("/vault/kh-db.example")]));
    assert_eq!(h.global_known_hosts_paths(&env).unwrap(), Some(vec![PathBuf::from("${KEYS}/global")]));
    assert_eq!(h.revoked_host_keys_path(&t).unwrap(), Some(PathBuf::from("/vault/revoked-db.example")));
    let tilde = SshConfig::parse("Host db\n IdentityFile ~/${KEYS}\n", Path::new("/")).resolve("db");
    let p = tilde.identity_paths(&t).unwrap().remove(0);
    assert!(p.ends_with("vault") && !p.starts_with("~"), "{}", p.display());
}

/// B43: a variable that is not set, or a `${` without its `}`, is an error that names the
/// option, its value and the variable, as it ends `ssh` before it connects ("invalid
/// environment variable expansion"). An empty variable is set.
#[test]
fn an_unset_variable_is_an_error() {
    let env = vars();
    let t = tokens(&env, "db", "me");
    let cfg = SshConfig::parse(
        "Host id\n IdentityFile ${NOPE}/id\nHost kh\n UserKnownHostsFile /k/a ${NOPE}\nHost rev\n RevokedHostKeys ${NOPE}\n\
         Host open\n IdentityFile /k/${KEYS\n",
        Path::new("/"),
    );
    assert_eq!(cfg.resolve("id").identity_paths(&t).unwrap_err(), "ssh_config's IdentityFile ${NOPE}/id: the environment variable NOPE is not set");
    assert!(cfg.resolve("kh").user_known_hosts_paths(&t).unwrap_err().starts_with("ssh_config's UserKnownHostsFile ${NOPE}: "));
    assert!(cfg.resolve("rev").revoked_host_keys_path(&t).unwrap_err().contains("NOPE is not set"));
    assert!(cfg.resolve("open").identity_paths(&t).unwrap_err().contains("no closing"));
    let env = with_vars(&[("EMPTY", "")]);
    let empty = tokens(&env, "db", "me");
    let cfg = SshConfig::parse("Host db\n IdentityFile /k${EMPTY}/id\n", Path::new("/"));
    assert_eq!(cfg.resolve("db").identity_paths(&empty).unwrap(), [PathBuf::from("/k/id")]);
}

/// B43: `Include ${NAME}/…` reads the folder the variable names; one whose variable is not
/// set is left out and the rest of the file still counts, as `ssh -G` does ("Unable to
/// expand user config file").
#[test]
fn include_takes_variables_and_passes_over_unset_ones() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("extra.conf"), "Host extra\n  Port 2201\n").unwrap();
    let conf = dir.path().display().to_string();
    let env = with_vars(&[("CONF", &conf)]);
    fs::write(dir.path().join("config"), "Include ${NOPE}/x.conf ${CONF}/extra.conf\nHost after\n  Port 2202\n").unwrap();
    let cfg = SshConfig::load(&dir.path().join("config"), &env).unwrap();
    assert_eq!(cfg.resolve("extra").port, Some(2201));
    assert_eq!(cfg.resolve("after").port, Some(2202));
}

/// `RevokedHostKeys`: the first value wins, `none` included; `~` and tokens are expanded.
#[test]
fn revoked_host_keys() {
    let cfg = SshConfig::parse("Host off\n RevokedHostKeys none\nHost *\n RevokedHostKeys ~/revoked-%h\nHost later\n RevokedHostKeys /never\n", Path::new("/"));
    let t = tok("db.example", "me");
    assert_eq!(cfg.resolve("off").revoked_host_keys_path(&t).unwrap(), None);
    let p = cfg.resolve("later").revoked_host_keys_path(&t).unwrap().unwrap();
    assert!(p.ends_with("revoked-db.example") && !p.starts_with("~"), "{}", p.display());
    assert_eq!(SshConfig::default().resolve("x").revoked_host_keys_path(&t).unwrap(), None);
}

/// `CASignatureAlgorithms` as the `ssh -G` of OpenSSH 10.6 prints it for each form: the
/// default, a list in place of it, `+` after it, `^` before it, `-` with patterns out of it.
/// A name ssh does not know ends ssh ("Bad key types"), so it is an error here.
#[test]
fn ca_signature_algorithms_follow_ssh() {
    let names = |v: Option<&str>| ca_signature_algorithms(v).unwrap().join(",");
    let default = "ssh-ed25519,ecdsa-sha2-nistp256,ecdsa-sha2-nistp384,ecdsa-sha2-nistp521,sk-ssh-ed25519@openssh.com,\
                   sk-ecdsa-sha2-nistp256@openssh.com,webauthn-sk-ecdsa-sha2-nistp256@openssh.com,rsa-sha2-512,rsa-sha2-256";
    assert_eq!(names(None), default);
    assert_eq!(names(Some("ssh-ed25519,rsa-sha2-512")), "ssh-ed25519,rsa-sha2-512");
    assert_eq!(names(Some("+ssh-rsa")), format!("{default},ssh-rsa"));
    assert_eq!(names(Some("^ssh-rsa")), format!("ssh-rsa,{default}"));
    assert_eq!(names(Some("-ssh-ed25519")), default.strip_prefix("ssh-ed25519,").unwrap());
    assert_eq!(names(Some("-rsa-*")), default.strip_suffix(",rsa-sha2-512,rsa-sha2-256").unwrap());
    assert!(ca_signature_algorithms(Some("bogus-alg")).unwrap_err().contains("bogus-alg"));
    let cfg = SshConfig::parse("Host a\n CASignatureAlgorithms +ssh-rsa\nHost *\n CASignatureAlgorithms ssh-ed25519\n", Path::new("/"));
    assert!(cfg.resolve("a").ca_signature_algorithms().unwrap().contains(&"ssh-rsa".to_owned()));
    assert_eq!(cfg.resolve("b").ca_signature_algorithms().unwrap(), ["ssh-ed25519"]);
}

/// Patterns in `CASignatureAlgorithms` as OpenSSH 10.6 reads them (`sshkey_names_valid2(…, 1,
/// 1)` in `readconf.c`, then `kex_assemble_names`): outside `-`, each entry stands for every
/// algorithm ssh knows that it matches, in ssh's own order; ssh's known names beyond the
/// defaults count. Before, any pattern outside `-` was refused as an unknown name.
#[test]
fn ca_signature_algorithms_take_patterns() {
    let names = |v: &str| ca_signature_algorithms(Some(v)).unwrap().join(",");
    assert_eq!(names("ecdsa-sha2-*"), "ecdsa-sha2-nistp256,ecdsa-sha2-nistp384,ecdsa-sha2-nistp521");
    assert_eq!(names("ssh-ed25519,rsa-sha2-*"), "ssh-ed25519,rsa-sha2-256,rsa-sha2-512");
    assert_eq!(names("*rsa*"), "ssh-rsa,rsa-sha2-256,rsa-sha2-512");
    assert_eq!(names("ecdsa-sha2-nistp?84"), "ecdsa-sha2-nistp384");
    let default = ca_signature_algorithms(None).unwrap();
    assert_eq!(ca_signature_algorithms(Some("+ecdsa-sha2-*")).unwrap(), default);
    assert_eq!(names("+ssh-*"), format!("{},ssh-mldsa44-ed25519,ssh-rsa", default.join(",")));
    assert_eq!(names("^rsa-sha2-*").split(',').take(3).collect::<Vec<_>>(), ["rsa-sha2-256", "rsa-sha2-512", "ssh-ed25519"]);
    assert_eq!(names("^rsa-sha2-*").split(',').count(), default.len());
    // A pattern that matches only certificate types is one ssh accepts; it adds nothing.
    assert_eq!(ca_signature_algorithms(Some("+*-cert-v01@openssh.com")).unwrap(), default);
    // After `-`, a negated entry spares what it matches.
    assert_eq!(names("-rsa-*,!rsa-sha2-256"), format!("{},rsa-sha2-256", default[..default.len() - 2].join(",")));
    assert_eq!(names("-nothing-*"), default.join(","));
}

/// What ends `ssh` before it connects ends the connection here too, so nothing is checked
/// with a list ssh would never use: an unknown name, a certificate type, a pattern that
/// matches no key type, a negated entry outside `-`, and a list that leaves no algorithm.
#[test]
fn ca_signature_algorithms_refuse_what_ssh_refuses() {
    let refusal = |v: &str| ca_signature_algorithms(Some(v)).unwrap_err();
    assert!(refusal("+ssh-ed448").contains("\"ssh-ed448\", which is no signature algorithm"));
    assert!(refusal("ssh-ed25519-cert-v01@openssh.com").contains("a certificate type"));
    assert!(refusal("^ed448-*").contains("\"ed448-*\", which is no signature algorithm"));
    assert!(refusal("ssh-ed25519,!ssh-rsa").contains("a negated entry"));
    assert!(refusal("*-cert-v01@openssh.com").contains("leaves no signature algorithm"));
    assert!(refusal("-*").contains("leaves no signature algorithm"));
    assert!(refusal("SSH-ED25519").contains("no signature algorithm ssh knows"));
    assert!(refusal("+").contains("names no signature algorithm"));
    assert!(refusal("^ ,").contains("names no signature algorithm"));
    assert!(refusal("ssh-ed25519,,bogus").contains("\"bogus\", which is no signature algorithm"), "every entry is checked");
    // After `-` an empty list takes nothing out.
    assert_eq!(ca_signature_algorithms(Some("-")).unwrap(), DEFAULT_CA_SIGNATURE_ALGORITHMS.map(str::to_owned).to_vec());
}

/// B98: `Include` globs as glob(3) reads them, which `ssh` uses: a name that starts with `.`
/// is matched only by a pattern component that starts with `.` (`*` and `?` never match
/// it), and `[b]`, `[c-d]`, `[!abc]` are sets. Before, dot files were left out whatever the
/// pattern and `[` stood for itself, so the options in those files were lost.
#[test]
fn include_globs_dot_files_and_sets() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for (name, host, port) in [
        (".hosts-a", "dot", 2201),
        ("hosts-a", "undotted", 2202),
        ("set-a", "a", 2211),
        ("set-b", "b", 2212),
        ("set-c", "c", 2213),
        ("set-e", "e", 2215),
        (".set-b", "hidden", 2299),
    ] {
        fs::write(d.join(name), format!("Host {host}\n  Port {port}\n")).unwrap();
    }
    fs::write(d.join("config"), "Include .hosts-*\nInclude set-[b]\nInclude set-[c-d]\nInclude set-[!abc]\nInclude ?set-*\nInclude *-a\n").unwrap();
    let cfg = SshConfig::load(&d.join("config"), env()).unwrap();
    let port = |h: &str| cfg.resolve(h).port;
    assert_eq!(port("dot"), Some(2201));
    assert_eq!(port("b"), Some(2212));
    assert_eq!(port("c"), Some(2213));
    assert_eq!(port("e"), Some(2215));
    assert_eq!(port("undotted"), Some(2202));
    assert_eq!(port("a"), Some(2211));
    assert_eq!(port("hidden"), None);
}

/// B81: `Match all` always applies, as ssh_config(5) has it, so a `RevokedHostKeys` and a
/// `CASignatureAlgorithms` under it hold for every host. Before, every `Match` block was
/// left out, and a key the file revokes was accepted.
#[test]
fn match_all_applies() {
    let cfg = SshConfig::parse("Match all\n  RevokedHostKeys /etc/ssh/revoked_keys\n  CASignatureAlgorithms ssh-ed25519\n", Path::new("/"));
    let h = cfg.resolve("db");
    assert_eq!(h.revoked_host_keys_path(&tok("db", "me")).unwrap(), Some(PathBuf::from("/etc/ssh/revoked_keys")));
    assert_eq!(h.ca_signature_algorithms().unwrap(), ["ssh-ed25519"]);
}

/// `alias` resolved for the profile user `user` and the local user `local`.
fn resolve_as(cfg: &SshConfig, alias: &str, user: Option<&str>) -> HostConfig {
    cfg.resolve_as(alias, Who { user, local_user: "local" })
}

/// B81: the criteria this client can judge, as `match_cfg_line` in OpenSSH's `readconf.c`
/// judges them. `host` is the `HostName` met so far (its `%h` expanded) or else the alias,
/// whatever the case; `originalhost` the alias; `user` the profile's user, else a `User` met
/// so far, else the local user, case and all; `localuser` the local user. Comma lists,
/// `!` before a pattern or a criterion, `name=value`, several criteria ANDed, `!all`.
#[test]
fn match_criteria_are_judged_as_ssh_judges_them() {
    let cfg = SshConfig::parse(
        "Host db\n  HostName DB.Example\n\
         Match host db.example,!bad.example user admin\n  Port 2201\n\
         Match host=*.EXAMPLE !user admin\n  Port 2202\n\
         Match originalhost DB localuser other,local\n  HostKeyAlias by-local\n\
         Match localuser !local\n  User never\n\
         Match !all\n  User never\n\
         Match all\n  IdentityFile /k/all\n",
        Path::new("/"),
    );
    let admin = resolve_as(&cfg, "db", Some("admin"));
    assert_eq!(admin.port, Some(2201));
    assert_eq!(admin.host_key_alias.as_deref(), Some("by-local"));
    assert_eq!(admin.user, None);
    assert_eq!(admin.identity_files, ["/k/all"]);
    assert_eq!(resolve_as(&cfg, "db", Some("Admin")).port, Some(2202));
    assert_eq!(resolve_as(&cfg, "db", None).port, Some(2202));
    assert_eq!(resolve_as(&cfg, "bad.example", Some("admin")).port, None);
    assert_eq!(resolve_as(&cfg, "bad.example", Some("other")).port, Some(2202));
    assert_eq!(resolve_as(&cfg, "other", None).port, None);
    assert_eq!(resolve_as(&cfg, "other", None).host_key_alias, None);

    // `user` sees the `User` met so far, unless the profile names one.
    let cfg = SshConfig::parse("Host x\n  User cfg\nMatch user cfg\n  Port 2203\n", Path::new("/"));
    assert_eq!(resolve_as(&cfg, "x", None).port, Some(2203));
    assert_eq!(resolve_as(&cfg, "x", Some("mine")).port, None);
    // `host` before any `HostName` is the alias; after one, the name it gives.
    let cfg = SshConfig::parse("Match host x\n  Port 1\nHost x\n  HostName %h.lan\nMatch host x.lan\n  User lan\n", Path::new("/"));
    assert_eq!(resolve_as(&cfg, "x", None).port, Some(1));
    assert_eq!(resolve_as(&cfg, "x", None).user.as_deref(), Some("lan"));
}

/// B81: a `Match` line with `final` makes `ssh` read the files a second time (OpenSSH 10.6,
/// `CanonicalizeHostname` off): `canonical` and `final` hold only then, `!final` only in the
/// first reading. In the second, `Host` lines and `Match host` see the host name in lower
/// case, a `HostName` comes too late, and the first reading's values stay.
#[test]
fn match_final_reads_the_files_again() {
    let cfg = SshConfig::parse(
        "Host db\n  HostName Real.Example\n  User first\n\
         Match final host real.example\n  Port 2201\n\
         Host real.example\n  HostKeyAlias second\n  User second\n\
         Match !final\n  IdentityFile /k/first\n\
         Match canonical\n  IdentityFile /k/second\n\
         Match final\n  HostName ignored.example\n",
        Path::new("/"),
    );
    let h = resolve_as(&cfg, "db", None);
    assert_eq!(h.port, Some(2201));
    assert_eq!(h.host_key_alias.as_deref(), Some("second"));
    assert_eq!(h.user.as_deref(), Some("first"));
    assert_eq!(h.identity_files, ["/k/first", "/k/second"]);
    assert_eq!(h.host_name.as_deref(), Some("Real.Example"));
    // A `final` that is another criterion's argument asks for no second reading.
    let cfg = SshConfig::parse("Match user final\n  Port 1\nMatch canonical\n  User second\n", Path::new("/"));
    let h = resolve_as(&cfg, "x", Some("final"));
    assert_eq!((h.port, h.user), (Some(1), None));
    // Without a `final` anywhere there is no second reading.
    let cfg = SshConfig::parse("Match canonical\n  Port 1\nMatch !canonical\n  User first\n", Path::new("/"));
    assert_eq!((resolve_as(&cfg, "x", None).port, resolve_as(&cfg, "x", None).user.as_deref()), (None, Some("first")));
}

/// B81: a `RevokedHostKeys` or `CASignatureAlgorithms` under a `Match` this client cannot
/// judge (`exec`, `tagged`, a line `ssh` refuses, …) refuses the connection, naming both
/// lines: leaving it out could let in a key it keeps out. Not when a criterion it can judge
/// already fails, nor when a line before set the option, nor for other options there, which
/// are left out as before.
#[test]
fn a_match_that_cannot_be_judged_refuses_what_keeps_keys_out() {
    let cfg = SshConfig::parse("Host db\n  Port 22\nMatch exec \"check %h\"\n  User skipped\n  RevokedHostKeys /etc/ssh/revoked\n", Path::new("/"));
    let h = cfg.resolve("db");
    assert_eq!(h.user, None);
    assert_eq!(h.revoked_host_keys, None);
    let why = h.match_refusal.unwrap();
    assert!(why.contains("RevokedHostKeys on line 5 of ssh_config"), "{why}");
    assert!(why.contains("\"Match exec \"check %h\"\" on line 3 of ssh_config"), "{why}");
    assert!(why.contains("runs a command") && why.contains("via = \"system\""), "{why}");

    let tagged = SshConfig::parse("Match tagged prod\n  CASignatureAlgorithms ssh-ed25519\n", Path::new("/")).resolve("db");
    assert!(tagged.match_refusal.unwrap().contains("CASignatureAlgorithms on line 2"));
    let refused_by_ssh = SshConfig::parse("Match all host db\n  RevokedHostKeys /r\n", Path::new("/")).resolve("db");
    assert!(refused_by_ssh.match_refusal.unwrap().contains("ssh refuses the line"));
    for fine in [
        "Match host other exec \"check\"\n  RevokedHostKeys /r\n",
        "Host *\n  RevokedHostKeys /first\nMatch exec \"check\"\n  RevokedHostKeys /r\n",
        "Match exec \"check\"\n  HostName elsewhere\n  Port 2200\n",
    ] {
        let h = SshConfig::parse(fine, Path::new("/")).resolve("db");
        assert_eq!(h.match_refusal, None, "{fine}");
        assert_eq!((h.host_name, h.port), (None, None), "{fine}");
    }
}

/// B81: an `Include` under a `Match` is followed, as `ssh` follows it: what it brings in
/// applies only when the `Match` holds, the lines after it belong to the `Match` again, and
/// a `RevokedHostKeys` it brings in under a `Match` this client cannot judge refuses the
/// connection, naming the included file. Before, such an `Include` was left out.
#[test]
fn include_under_match_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::write(d.join("rev.conf"), "RevokedHostKeys /r/%h\nHost other\n  Port 2299\n").unwrap();
    fs::write(d.join("plain.conf"), "Port 2201\n").unwrap();
    fs::write(d.join("config"), "Match host db\n  Include rev.conf\n  User after\nMatch host nope\n  Include plain.conf\nHost *\n  Port 22\n").unwrap();
    let cfg = SshConfig::load(&d.join("config"), env()).unwrap();
    let db = resolve_as(&cfg, "db", None);
    assert_eq!(db.revoked_host_keys.as_deref(), Some("/r/%h"));
    assert_eq!((db.port, db.user.as_deref()), (Some(22), Some("after")));
    let other = resolve_as(&cfg, "other", None);
    assert_eq!((other.revoked_host_keys, other.port, other.user), (None, Some(22), None));

    fs::write(d.join("config"), "Match exec \"check\"\n  Include plain.conf rev.conf\n").unwrap();
    let cfg = SshConfig::load(&d.join("config"), env()).unwrap();
    let why = resolve_as(&cfg, "db", None).match_refusal.unwrap();
    let rev = d.join("rev.conf").display().to_string();
    assert!(why.contains(&format!("RevokedHostKeys on line 1 of {rev}")), "{why}");
    assert!(why.contains(&format!("on line 1 of {}", d.join("config").display())), "{why}");
    fs::write(d.join("config"), "Match exec \"check\"\n  Include plain.conf\n").unwrap();
    let cfg = SshConfig::load(&d.join("config"), env()).unwrap();
    assert_eq!(resolve_as(&cfg, "db", None), HostConfig::default());
}

/// The hop of `host` with the configuration in the file at `config`, or why there is none.
fn hop_of(config: &Path, host: &str) -> Result<crate::profile::Hop, String> {
    let cfg = SshConfig::load(config, env()).unwrap();
    crate::profile::resolve(&cfg, env(), &crate::SshProfile::new("x", host, crate::SshAuth::Agent)).map_err(|e| {
        assert_eq!(e.stage(), crate::Stage::Config, "{e}");
        e.to_string()
    })
}

/// A comment in Latin-1 costs neither the file it is in nor the rest of the configuration, in
/// the main file and in an included one: the `RevokedHostKeys` further down holds, as it does
/// in OpenSSH. Before, the included file was left out without a word, and the main one refused
/// every connection.
#[test]
fn a_file_that_is_not_utf8_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (config, extra) = (dir.path().join("config"), dir.path().join("extra.conf"));
    fs::write(&extra, b"# J\xf6rgs Liste\nRevokedHostKeys /r/revoked\n").unwrap();
    let include = format!("\nInclude \"{}\"\n", extra.display());
    fs::write(&config, [b"# f\xfcr alle", include.as_bytes(), b"Host db\n  Port 2200 # B\xfcro\n"].concat()).unwrap();
    let hop = hop_of(&config, "db").unwrap();
    assert_eq!((hop.port, hop.revoked_host_keys), (2200, Some(PathBuf::from("/r/revoked"))));
}

/// A file a wildcard finds is read whatever its name: one that is not UTF-8 was looked for
/// under another name before, and left out.
#[cfg(unix)]
#[test]
fn an_include_finds_a_file_whose_name_is_not_utf8() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: on Unix an OsStr's encoded bytes are the raw bytes, and any bytes are valid.
    let name = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(b"r\xe9voc.conf") };
    if let Err(e) = fs::write(dir.path().join(name), "RevokedHostKeys /r/revoked\n") {
        eprintln!("no file with such a name can be made here: {e}");
        return;
    }
    let config = dir.path().join("config");
    fs::write(&config, "Include *.conf\n").unwrap();
    assert_eq!(hop_of(&config, "db").unwrap().revoked_host_keys, Some(PathBuf::from("/r/revoked")));
}

/// An `Include` of a file that is there but cannot be read refuses every connection, naming the
/// file, the line that includes it and why, also under a `Host` for another host: OpenSSH ends
/// there too. What is not there, and a folder, are passed over, as OpenSSH does. Before, all of
/// them were.
#[test]
fn an_include_that_cannot_be_read_is_not_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let config = d.join("config");
    fs::create_dir(d.join("folder")).unwrap();
    fs::write(d.join("fine.conf"), "Port 2200\n").unwrap();
    let at = |file: &str| format!("\"{}\"", d.join(file).display());
    let passed_over = ["missing.conf", "missing/x.conf", "fine.conf/x", "missing/*.conf", "fold*", "fine.conf"].map(at);
    fs::write(&config, format!("Include {}\n", passed_over.join(" "))).unwrap();
    assert_eq!(hop_of(&config, "db").unwrap().port, 2200);

    // What PowerShell's `>` writes. OpenSSH ends on the first line, which it does not know.
    let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("RevokedHostKeys /r\r\n".bytes().flat_map(|b| [b, 0])).collect();
    fs::write(d.join("wide.conf"), utf16).unwrap();
    let (fine, wide) = (at("fine.conf"), at("wide.conf"));
    for include in [format!("Include {fine} {wide}\n"), format!("# two\nHost other\n  Include {wide}\n")] {
        fs::write(&config, &include).unwrap();
        let why = hop_of(&config, "db").err().unwrap();
        let line = include.lines().count();
        assert!(why.contains(&format!("Include on line {line} of {} names {}, ", config.display(), d.join("wide.conf").display())), "{why}");
        assert!(why.contains("it is in UTF-16"), "{why}");
    }
    // The aliases of the connection form still show.
    assert_eq!(SshConfig::load(&config, env()).unwrap().aliases(), ["other"]);

    // A name that is not UTF-8, in a file that is not either, names no file that could be found.
    fs::write(&config, b"Include r\xe9voc.conf\n").unwrap();
    assert!(hop_of(&config, "db").err().unwrap().contains("its name is not in UTF-8"));
}

/// The same for what the user may not read: a file, which ends OpenSSH too, and a folder whose
/// files a wildcard asks for or that is on the way to one, which OpenSSH passes over without a
/// word. A folder that a wildcard only came across is no reason to refuse. Skipped where
/// everything can be read (as root).
#[cfg(unix)]
#[test]
fn an_include_the_user_may_not_read_is_not_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let config = d.join("config");
    let allow = |path: &str, mode: &str| assert!(std::process::Command::new("chmod").arg(mode).arg(d.join(path)).status().unwrap().success());
    fs::create_dir(d.join("closed")).unwrap();
    fs::write(d.join("closed/x.conf"), "RevokedHostKeys /r\n").unwrap();
    fs::write(d.join("closed.conf"), "RevokedHostKeys /r\n").unwrap();
    allow("closed", "000");
    allow("closed.conf", "000");
    if fs::read(d.join("closed.conf")).is_ok() {
        eprintln!("everything can be read here");
        allow("closed", "700");
        return;
    }
    let mut results = Vec::new();
    for include in ["closed.conf", "*.conf", "closed/x.conf", "closed/*.conf", "clos*/x.conf", "clos*/*.conf"] {
        fs::write(&config, format!("Include \"{}\"\nPort 2200\n", d.join(include).display())).unwrap();
        results.push((include, hop_of(&config, "db").map(|h| h.port)));
    }
    // So that the folder can be removed.
    allow("closed", "700");
    for (include, ours) in results {
        if include.starts_with("clos*") {
            assert_eq!(ours, Ok(2200), "{include}");
        } else {
            let why = ours.unwrap_err();
            assert!(why.contains("cannot be read") && why.contains("denied") && why.contains("closed"), "{include}: {why}");
        }
    }
}

/// A known_hosts file whose path is not UTF-8 is an error: under the name it reads as there is
/// no file, which would pass for one that revokes nothing.
#[test]
fn a_known_hosts_path_that_is_not_utf8_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    for option in ["UserKnownHostsFile", "GlobalKnownHostsFile", "RevokedHostKeys"] {
        let line = [option.as_bytes(), b" /k/h\xf4tes\n"].concat();
        fs::write(&config, line).unwrap();
        let why = hop_of(&config, "db").err().unwrap();
        assert!(why.contains(&format!("ssh_config's {option} /k/h")) && why.contains("not in UTF-8"), "{why}");
    }
}
