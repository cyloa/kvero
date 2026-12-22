use super::*;

/// base64url without padding, for the made-up tokens.
fn encode(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// A token whose payload is `claims` (JSON). No signature: nothing on our side checks it.
fn jwt(claims: &str) -> String {
    format!("{}.{}.not-signed", encode(br#"{"alg":"none"}"#), encode(claims.as_bytes()))
}

#[test]
fn base64url_decodes_what_was_encoded() {
    for text in ["", "a", "ab", "abc", "abcd", "{\"upn\":\"ä@x\"}", "\u{fffd}~~~???>>>"] {
        assert_eq!(base64url(&encode(text.as_bytes())).as_deref(), Some(text.as_bytes()), "{text:?}");
    }
    assert_eq!(base64url("YWI="), Some(b"ab".to_vec()), "padding is taken too");
    assert_eq!(base64url("a+b/"), None, "plain base64 is not base64url");
}

/// The account comes from `upn`, else `preferred_username`, else `unique_name`, else a service
/// principal's `appid`; the tenant from `tid`, the expiry from `exp`.
#[test]
fn claims_name_the_account_tenant_and_expiry() {
    let c = claims(&jwt(r#"{"upn":"ann@contoso.com","tid":"t-1","exp":1796284945,"unique_name":"ann@contoso.com"}"#));
    assert_eq!(c, Claims { names: vec!["ann@contoso.com".into()], tenant: Some("t-1".into()), exp: Some(1796284945) });
    let c = claims(&jwt(r#"{"preferred_username":"bob@contoso.com"}"#));
    assert_eq!(c.names, ["bob@contoso.com"]);
    let c = claims(&jwt(r#"{"appid":"dddddddd-4444-4444-8444-dddddddddddd","idtyp":"app"}"#));
    assert_eq!(c.names, ["dddddddd-4444-4444-8444-dddddddddddd"]);
    let c = claims(&jwt(r#"{"unique_name":"live.com#carl@outlook.com","upn":""}"#));
    assert_eq!(c.names, ["live.com#carl@outlook.com"], "an empty claim is none");
}

/// A token that does not decode has no claims, and is still a token.
#[test]
fn a_token_without_readable_claims_still_counts() {
    for raw in ["opaque", "a.b.c", "a.%%%.c", &format!("x.{}.y", encode(b"not json"))] {
        assert_eq!(claims(raw), Claims::default(), "{raw}");
    }
    let t = Token::new(Secret::new("opaque"), Some("t-2".into()), Some(42));
    assert_eq!((t.account(), t.tenant.as_deref(), t.expires), (None, Some("t-2"), Some(42)), "az's word where the claims say nothing");
    assert_eq!(t.signed_in().to_string(), "an account the token does not name (tenant t-2)");
}

/// The account is compared without case, and with a guest's identity provider left out.
#[test]
fn a_token_is_for_its_names() {
    let t = Token::new(Secret::new(jwt(r#"{"upn":"Ann@Contoso.com"}"#)), None, None);
    assert!(t.is_for("ann@contoso.com") && t.is_for(" ANN@CONTOSO.COM "));
    assert!(!t.is_for("bob@contoso.com"));
    let guest = Token::new(Secret::new(jwt(r#"{"unique_name":"live.com#carl@outlook.com"}"#)), None, None);
    assert!(guest.is_for("carl@outlook.com") && guest.is_for("live.com#carl@outlook.com"));
    assert!(!guest.is_for("live.com"));
}

#[test]
fn a_token_is_kept_until_shortly_before_it_runs_out() {
    let at = |exp| Token::new(Secret::new("t"), None, exp);
    assert!(at(Some(10_000)).good_at(10_000 - MARGIN_SECS - 1));
    assert!(!at(Some(10_000)).good_at(10_000 - MARGIN_SECS));
    assert!(!at(None).good_at(0), "one whose expiry is not known is not kept");
}

/// `az`'s JSON as version 2.90 writes it (fields checked in E1); the token is taken from it,
/// the tenant and expiry from the token's claims before `az`'s.
#[test]
fn the_answer_gives_the_token() {
    let token = jwt(r#"{"upn":"ann@contoso.com","tid":"from-claims","exp":2000}"#);
    let json = format!(
        r#"{{"accessToken":"{token}","expiresOn":"2026-12-03 09:02:24.000000","expires_on":1999,"subscription":"s","tenant":"from-az","tokenType":"Bearer"}}"#
    );
    let t = answer(json.as_bytes()).unwrap();
    assert_eq!((t.secret.expose(), t.account(), t.tenant.as_deref(), t.expires), (token.as_str(), Some("ann@contoso.com"), Some("from-claims"), Some(2000)));
    let t = answer(br#"{"accessToken":"opaque","expires_on":"1999","tenant":"from-az"}"#).unwrap();
    assert_eq!((t.tenant.as_deref(), t.expires), (Some("from-az"), Some(1999)), "expires_on as a string");
    for bad in [&b"not json"[..], br#"{"expires_on":1}"#, br#"{"accessToken":""}"#, br#"{"accessToken":5}"#] {
        let e = answer(bad).err().unwrap();
        assert_eq!(e.stage, Stage::Token);
        assert!(!e.message.contains("not json"), "{}", e.message);
    }
}

#[test]
fn aadsts_codes_are_found() {
    assert_eq!(aadsts(b"ERROR: AADSTS50076: Due to a configuration change"), Some("AADSTS50076".into()));
    assert_eq!(aadsts(b"AADSTS: none, then AADSTS700082 here"), Some("AADSTS700082".into()));
    assert_eq!(aadsts(b"nothing"), None);
}

/// A pasted token is kept by the connection's id until shortly before it runs out (for as long
/// as the app runs when it does not say); one that ran out or was refused is gone, and the next
/// question can say there was one. A connection test that keeps nothing keeps none.
#[test]
fn pasted_tokens_are_kept_until_they_run_out() {
    let tokens = Tokens::default();
    let sql = at("shop.database.windows.net");
    let pasted = |id: Option<&str>| {
        let p = tokens.pasted(id, &sql);
        assert!(p.moved.is_none());
        (p.token.is_some(), p.again)
    };
    assert_eq!(pasted(None), (false, false));
    assert_eq!(pasted(Some("erp")), (false, false));
    let soon = |secs: u64| Token::new(Secret::new(jwt(&format!(r#"{{"exp":{}}}"#, now() + secs))), None, None);
    tokens.keep_pasted(Some("erp"), soon(3600), sql.clone());
    assert_eq!(pasted(Some("erp")), (true, false));
    tokens.forget_pasted("erp");
    assert_eq!(pasted(Some("erp")), (false, true), "refused: gone, and said");
    tokens.keep_pasted(Some("erp"), soon(10), sql.clone());
    assert_eq!(pasted(Some("erp")), (false, true), "about to run out");
    tokens.keep_pasted(Some("erp"), Token::new(Secret::new("opaque"), None, None), sql.clone());
    assert_eq!(pasted(Some("erp")), (true, false), "no expiry known: kept");
    tokens.keep_pasted(None, soon(3600), sql.clone());
    assert_eq!(tokens.pasted.lock().unwrap().len(), 1, "a connection test's is not kept");
    assert_eq!(pasted(None), (false, false));
}

/// A pasted token goes to the server it was pasted for and to Azure SQL's own, not to another
/// one that the connection names since; there the question can say so. It is kept meanwhile, for
/// a connection that goes back.
#[test]
fn a_pasted_token_does_not_follow_the_connection_elsewhere() {
    let tokens = Tokens::default();
    tokens.keep_pasted(Some("erp"), Token::new(Secret::new("opaque"), None, None), at("sql.acme.example"));
    let (own, elsewhere) = (at("sql.acme.example"), at("elsewhere.example"));
    assert!(tokens.pasted(Some("erp"), &own).token.is_some());
    let p = tokens.pasted(Some("erp"), &elsewhere);
    assert!(p.token.is_none() && !p.again);
    assert_eq!(p.moved, Some(Moved { from: Some(own.clone()) }));
    assert!(tokens.pasted(Some("erp"), &at("shop.database.windows.net")).token.is_some());
    assert!(tokens.pasted(Some("erp"), &own).token.is_some());
    tokens.forget_pasted("erp");
    assert_eq!(tokens.pasted(Some("erp"), &elsewhere).moved, None, "a token that is gone is none to ask about");
}

/// Where a token for the server named `host` goes.
fn at(host: &str) -> Target {
    Target::entra(&Connection { host: Some(host.into()), ..Connection::new(kvero_core::driver::Engine::Mssql) })
}

/// SQL's resource follows the cloud of the server's name: Azure Government's and Azure China's
/// are known, any other name is the public cloud's.
#[test]
fn the_cloud_comes_from_the_host() {
    assert_eq!(Resource::sql("kvero-12345.database.windows.net"), Resource::SQL);
    assert_eq!(Resource::sql("ERP.database.usgovcloudapi.net.").url, "https://database.usgovcloudapi.net/");
    assert_eq!(Resource::sql("erp.database.chinacloudapi.cn").url, "https://database.chinacloudapi.cn/");
    for other in ["", "10.0.4.12", "sql.internal", "usgovcloudapi.net.example.com"] {
        assert_eq!(Resource::sql(other), Resource::SQL, "{other}");
    }
}

/// Running `az` for real: a fake one, a script in a temporary folder. Unix only, where a
/// script runs as a program.
#[cfg(unix)]
mod cli {
    use std::path::Path;

    use super::*;

    /// Where a fake `az` keeps its record: one line per run, its arguments, and in `env` one
    /// line per run, the `AZURE_CONFIG_DIR` and `AZURE_CLOUD_NAME` it was run with (`-` for one
    /// not set). Its folder also holds the folders of the other clouds (`clouds`).
    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        /// A fake `az` whose body (sh) runs after it has written down its arguments.
        fn new(body: &str) -> Fake {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("az");
            let runs = dir.path().join("runs");
            let env = dir.path().join("env");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho \"$*\" >> '{}'\necho \"${{AZURE_CONFIG_DIR:--}} ${{AZURE_CLOUD_NAME:--}}\" >> '{}'\n{body}\n",
                    runs.display(),
                    env.display()
                ),
            )
            .unwrap();
            kvero_platform::process::make_executable(&script).unwrap();
            Fake { dir }
        }

        /// One that answers with `token` and exits 0, with noise on stderr as the real one has.
        fn answering(token: &str) -> Fake {
            Fake::new(&format!(
                "echo 'WARNING: A new version of Azure CLI is available.' >&2\n\
                 echo '{{\"accessToken\": \"{token}\", \"expires_on\": 1, \"tenant\": \"from-az\", \"tokenType\": \"Bearer\"}}'"
            ))
        }

        /// One whose token names the resource it was asked for (`token-sql`, `token-ai`,
        /// `token-la`), good for an hour.
        fn per_resource() -> Fake {
            Fake::new(&format!(
                r#"case "$*" in *applicationinsights*) aud=ai ;; *loganalytics*) aud=la ;; *) aud=sql ;; esac
echo "{{\"accessToken\": \"token-$aud\", \"expires_on\": {}}}""#,
                later()
            ))
        }

        /// One whose n-th run answers `token-<n>`, good for an hour.
        fn numbered() -> Fake {
            Fake::new(&format!(
                r#"n=$(wc -l < "$(dirname "$0")/runs")
echo "{{\"accessToken\": \"token-$((n))\", \"expires_on\": {}}}""#,
                later()
            ))
        }

        /// One that always answers `token`, good for an hour, after `wait` (a shell duration).
        fn always(token: &str, wait: &str) -> Fake {
            Fake::new(&format!("sleep {wait}\necho '{{\"accessToken\": \"{token}\", \"expires_on\": {}}}'", later()))
        }

        fn cli(&self) -> AzCli {
            let program = self.dir.path().join("az");
            AzCli { trust: allowed(self.dir.path(), &program), program, configured: true, timeout: Duration::from_secs(10), clouds: self.clouds() }
        }

        /// Where the folders of the clouds other than global Azure are.
        fn clouds(&self) -> PathBuf {
            self.dir.path().join("clouds")
        }

        /// The `AZURE_CONFIG_DIR` and `AZURE_CLOUD_NAME` of each run.
        fn env(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("env")).unwrap_or_default().lines().map(str::to_owned).collect()
        }

        /// What a connect gets: `tokens`, and this fake as the Azure CLI.
        fn entra(&self, tokens: &Arc<Tokens>) -> Entra {
            Entra { tokens: tokens.clone(), cli: self.cli() }
        }

        fn runs(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("runs")).unwrap_or_default().lines().map(str::to_owned).collect()
        }
    }

    /// The user's word on a program, kept in `dir`; one without a word there is refused, not
    /// asked about.
    fn unasked(dir: &Path) -> CliTrust {
        let events = crate::runtime::EventTx::to(std::sync::mpsc::channel().0);
        let secrets = Arc::new(kvero_core::secrets::Secrets::session_only("tests"));
        let (queue, _writer) = crate::secret_queue::SecretQueue::new(secrets, events.clone());
        let runs = crate::script::ScriptRuns::new(None, Vec::new(), Some(dir.join("trusted-scripts")));
        CliTrust::new(Arc::new(runs), Arc::new(crate::prompt::PromptHub::new(events, queue)), false)
    }

    /// [`unasked`] where the user let `program` run.
    fn allowed(dir: &Path, program: &Path) -> CliTrust {
        crate::script::allow_azure_cli(&dir.join("trusted-scripts"), &program.display().to_string());
        unasked(dir)
    }

    /// Runs `f` again while the fake could not be started for "Text file busy" (Linux's
    /// ETXTBSY): a child another test forked while this test's script was being written holds
    /// it open for a moment. No real `az` meets this.
    fn retry<T>(f: impl Fn() -> Result<T, DbError>) -> Result<T, DbError> {
        for _ in 0..50 {
            match f() {
                Err(e) if e.message.contains("Text file busy") => std::thread::sleep(Duration::from_millis(20)),
                r => return r,
            }
        }
        f()
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn later() -> u64 {
        now() + 3600
    }

    fn conn(tenant: Option<&str>, account: Option<&str>) -> Connection {
        let mut c = Connection::new(kvero_core::driver::Engine::Mssql);
        c.auth = DbAuth::EntraCli;
        c.tenant = tenant.map(str::to_owned);
        c.account = account.map(str::to_owned);
        c
    }

    /// The arguments are exactly these, with the resource asked for, `--tenant` only with a
    /// tenant; the noise on stderr does not matter when `az` succeeds.
    #[test]
    fn az_gets_a_fixed_argument_list() {
        let token = jwt(r#"{"upn":"ann@contoso.com"}"#);
        let fake = Fake::answering(&token);
        let t = retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).unwrap();
        assert_eq!(t.secret.expose(), token);
        retry(|| rt().block_on(fake.cli().token(Resource::SQL, Some("contoso.onmicrosoft.com")))).unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::APP_INSIGHTS, None))).unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::LOG_ANALYTICS, Some("contoso.onmicrosoft.com")))).unwrap();
        assert_eq!(
            fake.runs(),
            [
                "account get-access-token --resource https://database.windows.net/ --output json",
                "account get-access-token --resource https://database.windows.net/ --output json --tenant contoso.onmicrosoft.com",
                "account get-access-token --resource https://api.applicationinsights.io --output json",
                "account get-access-token --resource https://api.loganalytics.io --output json --tenant contoso.onmicrosoft.com",
            ]
        );
    }

    /// A tenant that is not a domain or a GUID never reaches `az`.
    #[test]
    fn a_strange_tenant_is_refused_before_az_runs() {
        let fake = Fake::answering("t");
        for bad in ["a b", "x&calc", "t\"", "", "a;b"] {
            let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, Some(bad)))).err().unwrap();
            assert_eq!(e.stage, Stage::Token, "{bad}");
        }
        assert!(fake.runs().is_empty());
    }

    /// The real `az`'s answer when it is not signed in (checked in E1), with and without a
    /// tenant; none of stderr reaches the message.
    #[test]
    fn not_signed_in_says_to_run_az_login() {
        let fake = Fake::new("echo \"ERROR: Please run 'az login' to setup account. secret-ish\" >&2\nexit 1");
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).err().unwrap();
        assert_eq!((e.stage, e.message.as_str()), (Stage::Token, "the Azure CLI is not signed in: run `az login`, then try again"));
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, Some("contoso.com")))).err().unwrap();
        assert!(e.message.contains("`az login --tenant contoso.com`"), "{}", e.message);
        // Another cloud has its own folder, which `az login` is run with.
        let china = fake.clouds().join("AzureChinaCloud");
        let want =
            format!("the Azure CLI is not signed in to AzureChinaCloud: run `az login` with AZURE_CONFIG_DIR set to {}, then try again", china.display());
        let e = retry(|| rt().block_on(fake.cli().token(Resource::sql("erp.database.chinacloudapi.cn"), None))).err().unwrap();
        assert_eq!(e.message, want);
        let e = retry(|| rt().block_on(fake.cli().token(Resource::azure_monitor(AzureTargetKind::Workspace, Cloud::China), None))).err().unwrap();
        assert_eq!(e.message, want);
        let e = retry(|| rt().block_on(fake.cli().token(Resource::sql("erp.database.usgovcloudapi.net"), Some("contoso.us")))).err().unwrap();
        let gov = fake.clouds().join("AzureUSGovernment");
        assert!(
            e.message.ends_with(&format!(": run `az login --tenant contoso.us` with AZURE_CONFIG_DIR set to {}, then try again", gov.display())),
            "{}",
            e.message
        );
    }

    /// A cloud other than global Azure runs `az` in a folder of its own, which it makes for the
    /// user alone with a configuration naming the cloud, so that `az login` there signs in to it;
    /// and names the cloud for the run too. Global Azure runs `az` as the user has it, its
    /// folder and cloud as the environment says. A configuration already there is kept.
    #[test]
    fn another_cloud_runs_az_in_a_folder_of_its_own() {
        let fake = Fake::answering(&jwt(r#"{"upn":"ann@contoso.com"}"#));
        retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::sql("erp.database.chinacloudapi.cn"), None))).unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::azure_monitor(AzureTargetKind::App, Cloud::China), None))).unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::sql("erp.database.usgovcloudapi.net"), None))).unwrap();
        let (china, gov) = (fake.clouds().join("AzureChinaCloud"), fake.clouds().join("AzureUSGovernment"));
        let own = |var: &str| std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "-".into());
        assert_eq!(
            fake.env(),
            [
                format!("{} {}", own("AZURE_CONFIG_DIR"), own("AZURE_CLOUD_NAME")),
                format!("{} AzureChinaCloud", china.display()),
                format!("{} AzureChinaCloud", china.display()),
                format!("{} AzureUSGovernment", gov.display()),
            ]
        );
        assert_eq!(std::fs::read_to_string(china.join("config")).unwrap(), "[cloud]\nname = AzureChinaCloud\n");
        assert_eq!(std::fs::read_to_string(gov.join("config")).unwrap(), "[cloud]\nname = AzureUSGovernment\n");
        assert_eq!(kvero_platform::paths::is_private(&china), Some(true), "the folder will hold the sign-in's tokens");

        std::fs::write(china.join("config"), "[cloud]\nname = AzureChinaCloud\n[core]\noutput = table\n").unwrap();
        retry(|| rt().block_on(fake.cli().token(Resource::sql("erp.database.chinacloudapi.cn"), None))).unwrap();
        assert_eq!(std::fs::read_to_string(china.join("config")).unwrap(), "[cloud]\nname = AzureChinaCloud\n[core]\noutput = table\n", "kept");
    }

    /// Azure Monitor's resources follow the cloud the profile names: Azure in China's are the
    /// Azure CLI's own for that cloud, and `az` has to be set to it.
    #[test]
    fn azure_monitor_resources_follow_the_cloud() {
        let of = |kind, cloud| {
            let r = Resource::azure_monitor(kind, cloud);
            (r.url, r.az_cloud)
        };
        assert_eq!(of(AzureTargetKind::App, Cloud::Global), ("https://api.applicationinsights.io", "AzureCloud"));
        assert_eq!(of(AzureTargetKind::Workspace, Cloud::Global), ("https://api.loganalytics.io", "AzureCloud"));
        assert_eq!(of(AzureTargetKind::App, Cloud::China), ("https://api.applicationinsights.azure.cn", "AzureChinaCloud"));
        assert_eq!(of(AzureTargetKind::Workspace, Cloud::China), ("https://api.loganalytics.azure.cn", "AzureChinaCloud"));
        assert_eq!(
            (Resource::APP_INSIGHTS, Resource::LOG_ANALYTICS),
            (Resource::azure_monitor(AzureTargetKind::App, Cloud::Global), Resource::azure_monitor(AzureTargetKind::Workspace, Cloud::Global))
        );
    }

    /// An `AADSTS` code reaches the message, and nothing else of stderr does.
    #[test]
    fn an_aadsts_code_reaches_the_message() {
        let fake = Fake::new(
            "echo 'ERROR: AADSTS50076: Due to a configuration change made by your administrator, you must use MFA. \
             Run the command below to authenticate interactively: az login --scope x token=eyJhidden' >&2\nexit 1",
        );
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, Some("contoso.com")))).err().unwrap();
        assert_eq!(e.message, "the Azure CLI could not get a token (AADSTS50076, tenant contoso.com): run `az login --tenant contoso.com`, then try again");
    }

    #[test]
    fn any_other_failure_names_the_exit_code() {
        let fake = Fake::new("echo 'Traceback: something private' >&2\nexit 3");
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).err().unwrap();
        assert!(e.message.starts_with("the Azure CLI failed (exit code 3); "), "{}", e.message);
        assert!(!e.message.contains("private"));
    }

    /// A hang ends at the time limit, and what the script started ends with it (the real `az`
    /// is a script that starts Python).
    #[test]
    fn a_hang_ends_at_the_time_limit_with_what_it_started() {
        let pid_file = tempfile::tempdir().unwrap();
        let pid_path = pid_file.path().join("pid");
        let fake = Fake::new(&format!("sleep 60 & echo $! > '{}'\nwait", pid_path.display()));
        let cli = AzCli { timeout: Duration::from_secs(1), ..fake.cli() };
        let started = std::time::Instant::now();
        let e = retry(|| rt().block_on(cli.token(Resource::SQL, None))).err().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!((e.stage, e.message.as_str()), (Stage::Token, "the Azure CLI (az) did not answer within 1 s"));
        let sleep: u32 = std::fs::read_to_string(&pid_path).unwrap().trim().parse().unwrap();
        let gone = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            !kvero_platform::process::is_alive(sleep)
        });
        assert!(gone, "the script's child {sleep} is still running");
    }

    /// A cancel while `az` runs drops the run's future: that ends `az` itself (`kill_on_drop`)
    /// and, as for the time limit, what it started (the real `az` is a script that starts
    /// Python), which would otherwise run on unseen.
    #[test]
    fn a_cancel_ends_what_az_started() {
        let pid_file = tempfile::tempdir().unwrap();
        let pid_path = pid_file.path().join("pid");
        let fake = Fake::new(&format!("sleep 60 & echo \"$! $$\" > '{}'\nwait", pid_path.display()));
        let cli = fake.cli();
        let rt = rt();
        loop {
            // The cancel: the token's future is dropped after 500 ms.
            match rt.block_on(async { tokio::time::timeout(Duration::from_millis(500), cli.token(Resource::LOG_ANALYTICS, None)).await }) {
                Ok(Err(e)) if e.message.contains("Text file busy") => std::thread::sleep(Duration::from_millis(20)),
                Ok(r) => panic!("az ended by itself: {:?}", r.err()),
                Err(_) => break,
            }
        }
        let text = std::fs::read_to_string(&pid_path).unwrap();
        let (sleep, group): (u32, u32) = {
            let mut it = text.split_whitespace().map(|n| n.parse().unwrap());
            (it.next().unwrap(), it.next().unwrap())
        };
        let gone = (0..60).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            !kvero_platform::process::is_alive(sleep)
        });
        // Whatever the test found, nothing it started outlives it.
        kvero_platform::process::end_group(group);
        assert!(gone, "3 s after the cancel, the child {sleep} that az started is still running");
    }

    /// A run of `az` belongs to the caller that started it: when that one gives up, the run
    /// and what it started end (above), and a caller still waiting for it starts a run of its
    /// own and gets its token.
    #[test]
    fn a_waiter_runs_az_itself_when_the_first_caller_gives_up() {
        let fake = Fake::always("shared", "0.5");
        let tokens = Arc::new(Tokens::default());
        let c = conn(None, None);
        let want = TokenFor::of(&c, Resource::LOG_ANALYTICS);
        // As the one on `PATH`, about which the record is not read: the callers come in this order.
        let entra = Entra { tokens: tokens.clone(), cli: AzCli { configured: false, ..fake.cli() } };
        let (first, waiter) = retry(|| {
            let (first, waiter) = rt().block_on(async {
                let ask = || entra.token(&want, false);
                tokio::join!(tokio::time::timeout(Duration::from_millis(200), ask()), ask())
            });
            waiter.map(|w| (first, w))
        })
        .unwrap();
        assert!(first.is_err(), "the first caller gave up");
        assert_eq!(waiter.secret.expose(), "shared");
        assert_eq!(fake.runs().len(), 2, "the first run, cut short, and the waiter's own");
    }

    /// A missing `az` names where it was looked for: the setting, or `PATH`.
    #[test]
    fn a_missing_az_says_where_it_was_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        // The user is not asked about a program that is not there.
        let trust = unasked(dir.path());
        let clouds = dir.path().join("clouds");
        let configured =
            AzCli { program: dir.path().join("no-az"), configured: true, trust: trust.clone(), timeout: Duration::from_secs(5), clouds: clouds.clone() };
        let e = retry(|| rt().block_on(configured.token(Resource::SQL, None))).err().unwrap();
        assert!(e.message.starts_with("the Azure CLI was not found at ") && e.message.contains("[azure] cli"), "{}", e.message);
        let on_path = AzCli { program: "kvero-test-no-such-az".into(), configured: false, trust, timeout: Duration::from_secs(5), clouds };
        let e = retry(|| rt().block_on(on_path.token(Resource::SQL, None))).err().unwrap();
        assert!(e.message.starts_with("the Azure CLI (az) is not installed or not on PATH"), "{}", e.message);
    }

    /// The setting's path with `~` is the home folder's.
    #[test]
    fn the_setting_names_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let new = |setting| AzCli::new(setting, PathBuf::new(), unasked(dir.path()));
        assert!(!new(None).configured);
        assert!(!new(Some("  ")).configured);
        let c = new(Some("/opt/az/bin/az"));
        assert_eq!((c.program.as_path(), c.configured), (Path::new("/opt/az/bin/az"), true));
    }

    /// Ten connections to one tenant run `az` once; another tenant, and a connection test,
    /// run it again.
    #[test]
    fn a_kept_token_spares_running_az() {
        let fake = Fake::answering(&jwt(&format!(r#"{{"upn":"ann@contoso.com","exp":{}}}"#, later())));
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        for _ in 0..3 {
            retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), false))).unwrap();
        }
        assert_eq!(fake.runs().len(), 1);
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(Some("Contoso.com"), None), false))).unwrap();
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(Some("contoso.com"), None), false))).unwrap();
        assert_eq!(fake.runs().len(), 2, "one more for the tenant, in any case");
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), true))).unwrap();
        assert_eq!(fake.runs().len(), 3, "fresh runs az");

        // A server in Azure Government gets a token for its own cloud, never the public one's.
        let mut gov = conn(None, None);
        gov.host = Some("erp.database.usgovcloudapi.net".into());
        for _ in 0..2 {
            retry(|| rt.block_on(fake.entra(&tokens).for_connection(&gov, false))).unwrap();
        }
        let runs = fake.runs();
        assert_eq!(runs.len(), 4, "one more for the other cloud, then kept");
        assert_eq!(runs[3], "account get-access-token --resource https://database.usgovcloudapi.net/ --output json");
    }

    /// A token that runs out soon, or whose expiry is not known, is not handed out again.
    #[test]
    fn a_token_about_to_run_out_is_not_kept() {
        let fake = Fake::answering(&jwt(&format!(r#"{{"upn":"ann@contoso.com","exp":{}}}"#, now() + 60)));
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), false))).unwrap();
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), false))).unwrap();
        assert_eq!(fake.runs().len(), 2);
    }

    /// The connection's account is checked without case; a token for someone else is refused,
    /// and a kept one for someone else is not handed out but `az` asked again.
    #[test]
    fn the_account_is_checked() {
        let token = jwt(&format!(r#"{{"upn":"Ann@Contoso.com","tid":"t-1","exp":{}}}"#, later()));
        let fake = Fake::answering(&token);
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, Some("ann@contoso.com")), false))).unwrap();
        let e = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, Some("bob@contoso.com")), false))).err().unwrap();
        assert_eq!(e.stage, Stage::Token);
        assert!(e.message.starts_with("the Azure CLI is signed in as Ann@Contoso.com, the connection expects bob@contoso.com"), "{}", e.message);
        assert_eq!(fake.runs().len(), 2, "Bob's token is kept apart from Ann's, so az was asked for it");
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, Some("ann@contoso.com")), false))).unwrap();
        assert_eq!(fake.runs().len(), 2, "Ann's is kept");
        let e = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, Some("bob@contoso.com")), false))).err().unwrap();
        assert!(e.message.contains("expects bob@contoso.com"), "{}", e.message);
        assert_eq!(fake.runs().len(), 3, "the wrong token was not kept for Bob, so az runs again");
        retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), false))).unwrap();
        assert_eq!(fake.runs().len(), 4, "a connection without an account has a token of its own");
    }

    /// One whose token is for the account `az` keeps for the subscription asked by
    /// `--subscription` (`ann` for subscriptions starting with `a`, else `bob`), in the tenant
    /// `tid`, or for `--tenant`, `ann`'s; good for an hour, after `wait`.
    fn by_subscription(tid: &str, wait: &str) -> Fake {
        Fake::new(&format!(
            r#"sleep {wait}
case "$*" in *"--subscription a"*) who=ann ;; *"--subscription"*) who=bob ;; *) who=ann ;; esac
n=$(wc -l < "$(dirname "$0")/runs")
claims=$(printf '{{"upn":"%s@contoso.com","tid":"{tid}","exp":{}}}' "$who" | base64 | tr -d '\n=' | tr '+/' '-_')
echo "{{\"accessToken\": \"x.$claims.$n\", \"expires_on\": {}}}""#,
            later(),
            later()
        ))
    }

    const TID: &str = "11111111-1111-4111-8111-111111111111";
    const SUB_ANN_1: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const SUB_ANN_2: &str = "aaaaaaaa-0000-4000-8000-000000000002";
    const SUB_BOB: &str = "bbbbbbbb-0000-4000-8000-000000000001";

    fn by_sub(tenant: Option<&str>, account: Option<&str>, subscription: &str) -> Connection {
        let mut c = conn(tenant, account);
        c.subscription = Some(subscription.into());
        c
    }

    /// Two profiles in one tenant that name different subscriptions and no account get a token
    /// each, also when they connect at once: two runs of `az`, each with its own
    /// `--subscription`, and never `--tenant` beside it.
    #[test]
    fn two_subscriptions_without_an_account_get_two_tokens() {
        let fake = by_subscription(TID, "0.3");
        let tokens = Arc::new(Tokens::default());
        let entra = fake.entra(&tokens);
        let (ann, bob) = (by_sub(Some(TID), None, SUB_ANN_1), by_sub(Some(TID), None, SUB_BOB));
        let (a, b) = retry(|| {
            rt().block_on(async {
                let (a, b) = tokio::join!(entra.for_connection(&ann, false), entra.for_connection(&bob, false));
                Ok((a?, b?))
            })
        })
        .unwrap();
        assert_eq!((a.account(), b.account()), (Some("ann@contoso.com"), Some("bob@contoso.com")));
        let mut runs = fake.runs();
        runs.sort();
        assert_eq!(
            runs,
            [
                format!("account get-access-token --resource https://database.windows.net/ --output json --subscription {SUB_ANN_1}"),
                format!("account get-access-token --resource https://database.windows.net/ --output json --subscription {SUB_BOB}"),
            ]
        );
        // Each kept by its subscription.
        retry(|| rt().block_on(entra.for_connection(&ann, false))).unwrap();
        retry(|| rt().block_on(entra.for_connection(&bob, false))).unwrap();
        assert_eq!(fake.runs().len(), 2);
    }

    /// Two subscriptions of one account in one tenant share its token, whichever asked first.
    #[test]
    fn two_subscriptions_of_one_account_share_a_token() {
        let fake = by_subscription(TID, "0");
        let tokens = Arc::new(Tokens::default());
        let entra = fake.entra(&tokens);
        let first = retry(|| rt().block_on(entra.for_connection(&by_sub(Some(TID), Some("ann@contoso.com"), SUB_ANN_1), false))).unwrap();
        let second = retry(|| rt().block_on(entra.for_connection(&by_sub(Some(TID), Some("Ann@Contoso.com"), SUB_ANN_2), false))).unwrap();
        assert_eq!(first.secret, second.secret);
        assert_eq!(fake.runs().len(), 1);
        // Bob's, in the same tenant, is his own.
        retry(|| rt().block_on(entra.for_connection(&by_sub(Some(TID), Some("bob@contoso.com"), SUB_BOB), false))).unwrap();
        assert_eq!(fake.runs().len(), 2);
    }

    /// A token of another tenant than the GUID asked for is an error and not kept: the next
    /// connect runs `az` again. A tenant named by its domain is not compared.
    #[test]
    fn a_token_of_another_tenant_is_not_kept() {
        let fake = by_subscription("33333333-3333-4333-8333-333333333333", "0");
        let tokens = Arc::new(Tokens::default());
        let entra = fake.entra(&tokens);
        let c = by_sub(Some(TID), Some("ann@contoso.com"), SUB_ANN_1);
        let e = retry(|| rt().block_on(entra.for_connection(&c, false))).err().unwrap();
        assert!(
            e.message.starts_with("the Azure CLI gave a token of tenant 33333333-3333-4333-8333-333333333333, the connection is for tenant 1111"),
            "{}",
            e.message
        );
        assert!(retry(|| rt().block_on(entra.for_connection(&c, false))).is_err());
        assert_eq!(fake.runs().len(), 2, "nothing was kept");
        assert!(tokens.kept.lock().unwrap().is_empty());
        retry(|| rt().block_on(entra.for_connection(&by_sub(Some("contoso.com"), None, SUB_ANN_1), false))).unwrap();
    }

    /// A delegated subscription's database asks by its own tenant (`--tenant`, no
    /// subscription), which `az` answers for its default subscription's account: another
    /// account than the listing's fails saying how to make one of its subscriptions the default.
    #[test]
    fn a_delegated_database_asks_by_tenant() {
        let fake = by_subscription(TID, "0");
        let tokens = Arc::new(Tokens::default());
        let entra = fake.entra(&tokens);
        let c = conn(Some(TID), Some("bob@contoso.com"));
        let e = retry(|| rt().block_on(entra.for_connection(&c, false))).err().unwrap();
        assert!(e.message.starts_with("the Azure CLI answers for ann@contoso.com, the account of its default subscription"), "{}", e.message);
        assert!(e.message.contains("az account set --subscription"), "{}", e.message);
        assert_eq!(fake.runs(), [format!("account get-access-token --resource https://database.windows.net/ --output json --tenant {TID}")]);
        retry(|| rt().block_on(entra.for_connection(&conn(Some(TID), Some("ann@contoso.com")), false))).unwrap();
    }

    /// A subscription that is not a GUID never reaches `az`'s arguments.
    #[test]
    fn a_subscription_must_be_a_guid() {
        let fake = by_subscription(TID, "0");
        for bad in ["--debug", "abc", "aaaaaaaa-0000-4000-8000-00000000000g"] {
            let e = retry(|| rt().block_on(fake.cli().token_for(Allowed(()), Resource::SQL, None, Some(bad)))).err().unwrap();
            assert!(e.message.contains("is not a subscription's ID"), "{}", e.message);
        }
        assert!(fake.runs().is_empty());
    }

    /// Nor does a tenant that is none, also where the subscription decides and the tenant is no
    /// argument: a message would name it in the `az login` to run.
    #[test]
    fn a_strange_tenant_beside_a_subscription_is_refused() {
        let fake = by_subscription(TID, "0");
        let e = retry(|| rt().block_on(fake.cli().token_for(Allowed(()), Resource::SQL, Some("x; rm -rf ~"), Some(SUB_ANN_1)))).err().unwrap();
        assert!(e.message.contains("is not a domain or a GUID"), "{}", e.message);
        assert!(fake.runs().is_empty());
    }

    /// A token kept for a subscription was checked for the tenant its connection names: one
    /// that names the same subscription and another tenant does not get it unchecked.
    #[test]
    fn a_kept_token_is_for_the_tenant_it_was_checked_for() {
        let fake = by_subscription(TID, "0");
        let tokens = Arc::new(Tokens::default());
        let entra = fake.entra(&tokens);
        retry(|| rt().block_on(entra.for_connection(&by_sub(Some(TID), None, SUB_ANN_1), false))).unwrap();
        let other = by_sub(Some("33333333-3333-4333-8333-333333333333"), None, SUB_ANN_1);
        let e = retry(|| rt().block_on(entra.for_connection(&other, false))).err().unwrap();
        assert!(e.message.contains(&format!("gave a token of tenant {TID}, the connection is for tenant 3333")), "{}", e.message);
    }

    /// Two connections for one account and tenant that ask at once, one by its subscription and
    /// one by the tenant, which `az` answers for another account: the one's refusal is not the
    /// other's, whichever asked first.
    #[test]
    fn a_run_by_tenant_is_not_waited_for_by_subscription() {
        let (tenant, sub) = (conn(Some(TID), Some("bob@contoso.com")), by_sub(Some(TID), Some("bob@contoso.com"), SUB_BOB));
        for tenant_first in [true, false] {
            let fake = by_subscription(TID, "0.3");
            let tokens = Arc::new(Tokens::default());
            let entra = fake.entra(&tokens);
            let (by_tenant, by_sub) = rt().block_on(async {
                if tenant_first {
                    tokio::join!(entra.for_connection(&tenant, false), entra.for_connection(&sub, false))
                } else {
                    let (s, t) = tokio::join!(entra.for_connection(&sub, false), entra.for_connection(&tenant, false));
                    (t, s)
                }
            });
            // Another test's fork can hold a fake open for a moment; that run says nothing.
            let busy = |r: &Result<Token, DbError>| r.as_ref().is_err_and(|e| e.message.contains("Text file busy"));
            if busy(&by_tenant) || busy(&by_sub) {
                continue;
            }
            assert_eq!(by_sub.unwrap().account(), Some("bob@contoso.com"));
            assert!(by_tenant.err().unwrap().message.starts_with("the Azure CLI answers for ann@contoso.com"));
            assert_eq!(fake.runs().len(), 2);
        }
    }

    /// A token that does not say whose it is: a connection with an account is refused, one
    /// without connects.
    #[test]
    fn an_opaque_token_and_an_account() {
        let fake = Fake::answering("opaque-token");
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        let e = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, Some("ann@contoso.com")), false))).err().unwrap();
        assert!(e.message.starts_with("the token from the Azure CLI does not say whose it is"), "{}", e.message);
        let t = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&conn(None, None), false))).unwrap();
        assert_eq!(t.secret.expose(), "opaque-token");
    }

    /// One token per resource and tenant: a SQL connection and Azure Monitor ones in the same
    /// tenant each get the token for their own resource, each kept for the next; another tenant
    /// is another token.
    #[test]
    fn one_token_per_resource_and_tenant() {
        let fake = Fake::per_resource();
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        let contoso = conn(Some("contoso.com"), None);
        for _ in 0..3 {
            let sql = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&contoso, false))).unwrap();
            let ai = retry(|| rt.block_on(fake.entra(&tokens).token(&TokenFor::of(&contoso, Resource::APP_INSIGHTS), false))).unwrap();
            let la = retry(|| rt.block_on(fake.entra(&tokens).token(&TokenFor::of(&contoso, Resource::LOG_ANALYTICS), false))).unwrap();
            assert_eq!([sql.secret.expose(), ai.secret.expose(), la.secret.expose()], ["token-sql", "token-ai", "token-la"]);
        }
        assert_eq!(fake.runs().len(), 3, "az once for each resource");
        let fabrikam = conn(Some("fabrikam.com"), None);
        retry(|| rt.block_on(fake.entra(&tokens).token(&TokenFor::of(&fabrikam, Resource::APP_INSIGHTS), false))).unwrap();
        let runs = fake.runs();
        assert_eq!(runs.len(), 4, "once more for the other tenant");
        assert_eq!(runs[3], "account get-access-token --resource https://api.applicationinsights.io --output json --tenant fabrikam.com");
    }

    /// Tabs that ask at once (a restored session) wait for one run of `az` and all take its
    /// token.
    #[test]
    fn tabs_that_ask_at_once_run_az_once() {
        let fake = Fake::always("shared", "0.3");
        let tokens = Arc::new(Tokens::default());
        let c = conn(None, None);
        let want = TokenFor::of(&c, Resource::LOG_ANALYTICS);
        let entra = fake.entra(&tokens);
        let all = retry(|| {
            rt().block_on(async {
                let ask = || entra.token(&want, false);
                let (a, b, c, d, e) = tokio::join!(ask(), ask(), ask(), ask(), ask());
                [a, b, c, d, e].into_iter().collect::<Result<Vec<Token>, DbError>>()
            })
        })
        .unwrap();
        assert!(all.iter().all(|t| t.secret.expose() == "shared"));
        assert_eq!(fake.runs().len(), 1);
    }

    /// A token the server refused is dropped and `az` runs once more; its fresh token is kept
    /// for the next request. A tab that was refused the old token meanwhile takes the fresh
    /// one without running `az` again.
    #[test]
    fn a_refused_token_is_dropped_and_renewed() {
        let fake = Fake::numbered();
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        let c = conn(Some("contoso.com"), None);
        let want = TokenFor::of(&c, Resource::APP_INSIGHTS);
        let first = retry(|| rt.block_on(fake.entra(&tokens).token(&want, false))).unwrap();
        assert_eq!(first.secret.expose(), "token-1");
        let fresh = retry(|| rt.block_on(fake.entra(&tokens).refused(&want, &first.secret))).unwrap();
        assert_eq!(fresh.as_ref().map(|t| t.secret.expose()), Some("token-2"));
        let other_tab = retry(|| rt.block_on(fake.entra(&tokens).refused(&want, &first.secret))).unwrap();
        assert_eq!(other_tab.as_ref().map(|t| t.secret.expose()), Some("token-2"), "renewed meanwhile: taken as it is");
        let next = retry(|| rt.block_on(fake.entra(&tokens).token(&want, false))).unwrap();
        assert_eq!(next.secret.expose(), "token-2");
        assert_eq!(fake.runs().len(), 2);
    }

    /// After the server refused a login's token: an `entra-cli` connection gets a fresh one
    /// from `az`, kept for the next login; a pasted token has no source of fresh ones, so the
    /// one kept for the connection is forgotten and the next login asks again. A connection
    /// test's typed token was never kept, and leaves the kept one alone.
    #[test]
    fn a_refused_login_token_is_renewed_or_forgotten() {
        let fake = Fake::numbered();
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        let cli = conn(None, None);
        let first = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&cli, false))).unwrap();
        let fresh = retry(|| rt.block_on(fake.entra(&tokens).renew(&cli, Some("erp")))).unwrap();
        assert_eq!((first.secret.expose(), fresh.as_ref().map(|t| t.secret.expose())), ("token-1", Some("token-2")));
        let kept = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&cli, false))).unwrap();
        assert_eq!(kept.secret.expose(), "token-2", "the fresh token is kept");

        let mut pasted = conn(None, None);
        pasted.auth = DbAuth::EntraToken;
        let sql = at("shop.database.windows.net");
        tokens.keep_pasted(Some("erp"), Token::new(Secret::new("pasted"), None, None), sql.clone());
        assert!(retry(|| rt.block_on(fake.entra(&tokens).renew(&pasted, None))).unwrap().is_none());
        assert!(tokens.pasted(Some("erp"), &sql).token.is_some(), "a test's typed token leaves the kept one alone");
        assert!(retry(|| rt.block_on(fake.entra(&tokens).renew(&pasted, Some("erp")))).unwrap().is_none());
        let p = tokens.pasted(Some("erp"), &sql);
        assert!(p.token.is_none() && p.again, "forgotten, and the next question says there was one");
        assert_eq!(fake.runs().len(), 2, "a pasted token never runs az");
    }

    /// When `az` hands out the refused token again, it is not sent a second time and not kept:
    /// every later request runs `az` once more and, while `az` hands out that same token,
    /// fails with the hint to sign in again instead of sending it. A different token from `az`
    /// ends that. Other resources and tenants are not touched.
    #[test]
    fn the_refused_token_is_not_sent_again() {
        let fake = Fake::always("same", "0");
        let tokens = Arc::new(Tokens::default());
        let rt = rt();
        let c = conn(Some("contoso.com"), None);
        let want = TokenFor::of(&c, Resource::LOG_ANALYTICS);
        let first = retry(|| rt.block_on(fake.entra(&tokens).token(&want, false))).unwrap();
        let again = retry(|| rt.block_on(fake.entra(&tokens).refused(&want, &first.secret))).unwrap();
        assert!(again.is_none());
        assert_eq!(fake.runs().len(), 2);
        let refused_again = "the Azure CLI hands out the token that was refused before: run `az login --tenant contoso.com`, then try again";
        for fresh in [false, true, false] {
            let e = retry(|| rt.block_on(fake.entra(&tokens).token(&want, fresh))).err().expect("the refused token is not handed out");
            assert_eq!((e.stage, e.message.as_str()), (Stage::Token, refused_again));
        }
        assert_eq!(fake.runs().len(), 5, "each request asks az again, and sends nothing");
        // A refusal that `az` cannot answer is its error, and the token stays refused.
        let broken = Fake::new("echo \"ERROR: Please run 'az login' to setup account.\" >&2\nexit 1");
        let e = retry(|| rt.block_on(broken.entra(&tokens).refused(&want, &first.secret))).err().unwrap();
        assert_eq!(e.message, "the Azure CLI is not signed in: run `az login --tenant contoso.com`, then try again");
        assert!(retry(|| rt.block_on(fake.entra(&tokens).token(&want, false))).is_err());
        // The same token for another resource or tenant is no concern of this refusal.
        let sql = retry(|| rt.block_on(fake.entra(&tokens).for_connection(&c, false))).unwrap();
        assert_eq!(sql.secret.expose(), "same");
        let other_tenant = conn(Some("fabrikam.com"), None);
        retry(|| rt.block_on(fake.entra(&tokens).token(&TokenFor::of(&other_tenant, Resource::LOG_ANALYTICS), false))).unwrap();
        // Once `az` hands out another token, that one is used and kept.
        let signed_in_again = Fake::always("new", "0");
        let t = retry(|| rt.block_on(signed_in_again.entra(&tokens).token(&want, false))).unwrap();
        assert_eq!(t.secret.expose(), "new");
        let kept = retry(|| rt.block_on(fake.entra(&tokens).token(&want, false))).unwrap();
        assert_eq!(kept.secret.expose(), "new");
    }

    /// Callers that ask while `az` runs take its answer, a failure too: a failing `az` fails
    /// them all at once, instead of each running it after the other (ten restored tabs would
    /// otherwise wait ten times its time limit).
    #[test]
    fn waiters_share_a_failing_run() {
        let fake = Fake::new("sleep 1\necho \"ERROR: Please run 'az login' to setup account.\" >&2\nexit 1");
        let tokens = Arc::new(Tokens::default());
        let c = conn(None, None);
        let want = TokenFor::of(&c, Resource::LOG_ANALYTICS);
        let entra = fake.entra(&tokens);
        // Each attempt counts its own runs and time: one that met "Text file busy" (another
        // test's fork holding the fake open) ran it too.
        let (all, runs, took) = retry(|| {
            let (from, started) = (fake.runs().len(), std::time::Instant::now());
            let r = rt().block_on(async {
                let ask = || entra.token(&want, false);
                let (a, b, c, d, e) = tokio::join!(ask(), ask(), ask(), ask(), ask());
                [a, b, c, d, e]
            });
            match r.iter().find_map(|r| r.as_ref().err().filter(|e| e.message.contains("Text file busy"))) {
                Some(e) => Err(e.clone()),
                None => Ok((r, fake.runs().len() - from, started.elapsed())),
            }
        })
        .unwrap();
        assert!(all.iter().all(|r| r.as_ref().is_err_and(|e| e.message == "the Azure CLI is not signed in: run `az login`, then try again")));
        assert_eq!(runs, 1, "one run of az for all five");
        assert!(took < Duration::from_millis(2500), "{took:?}");
        let ran = fake.runs().len();
        // The failure is not kept: the next request runs `az` again.
        assert!(retry(|| rt().block_on(entra.token(&want, false))).is_err());
        assert!(fake.runs().len() > ran);
    }

    /// No message of these tests holds the token.
    #[test]
    fn no_error_holds_the_token() {
        let token = jwt(r#"{"upn":"ann@contoso.com"}"#);
        let fake = Fake::new(&format!("echo '{token}' >&2\necho '{{\"accessToken\": \"{token}\"' \nexit 0"));
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).err().unwrap();
        assert!(!e.message.contains(&token) && !e.message.contains("eyJ"), "{}", e.message);
        let fake = Fake::new(&format!("echo '{token}' >&2\nexit 2"));
        let e = retry(|| rt().block_on(fake.cli().token(Resource::SQL, None))).err().unwrap();
        assert!(!e.message.contains(&token), "{}", e.message);
    }
}

/// Without a tenant the subscription decides whose token `az` gives: two of them never share
/// one, also where both name the account. In one tenant they do.
#[test]
fn subscriptions_without_a_tenant_have_their_own_tokens() {
    let of = |sub: &str, tenant: Option<&str>| {
        let mut c = Connection::new(kvero_core::driver::Engine::Mssql);
        c.account = Some("ann@contoso.com".into());
        c.subscription = Some(sub.into());
        c.tenant = tenant.map(str::to_string);
        TokenFor::of(&c, Resource::LOG_ANALYTICS).key()
    };
    let (a, b) = ("22222222-2222-4222-8222-222222222222", "44444444-4444-4444-8444-444444444444");
    assert_ne!(of(a, None), of(b, None));
    assert_ne!(of(a, Some(" ")), of(b, Some(" ")));
    assert_eq!(of(a, Some("contoso.com")), of(b, Some("contoso.com")));
}
