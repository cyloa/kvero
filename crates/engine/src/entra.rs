//! Microsoft Entra ID tokens (`docs/dev/plans/PLAN-ENTRA.md`): the token from the Azure CLI,
//! what a token says about itself, and the tokens kept in memory until shortly before they run
//! out. Azure SQL sends one at its login; Azure Monitor Logs with every request
//! (`PLAN-APPINSIGHTS.md` section 4). Each asks for a token of its own [`Resource`], and the
//! tokens are kept by resource and by whom they are for ([`TokenFor::key`]): the tenant and the
//! account, or the subscription `az` was asked with. A SQL connection and an Azure Monitor one in
//! the same tenant each get their own, two accounts in one tenant each theirs, and ten tabs of
//! either run `az` once. An `entra-token`
//! connection logs in with a token the user pastes instead, kept for the connection until it
//! runs out or is refused. [`Entra`] is what a connect is given to get either.
//!
//! `az` runs with a fixed argument list, no terminal and a time limit, never through a shell on
//! Unix. For global Azure it runs as the user has it set up (`~/.azure`, or their
//! `AZURE_CONFIG_DIR`); for any other cloud in a folder of Kvero's own for that cloud
//! ([`AzCli::config_dir`]), so that a sign-in to Azure in China and one to global Azure hold
//! side by side. Its answer is read into a [`Secret`] and the rest of it wiped. Its stderr is only
//! matched against known markers (the hint to run `az login`, `AADSTS` codes) and never shown or
//! logged, as some version of it could echo a token.
//!
//! A token's claims are read without checking its signature: the server checks it, and the
//! claims here only name the account and tell when the token runs out. A token whose claims
//! cannot be read still logs in (Microsoft documents access tokens as opaque to the client).

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kvero_core::config::{AzureTargetKind, Cloud, Connection, DbAuth, valid_guid, valid_tenant};
use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::Secret;
use kvero_core::targets::{Moved, Place, Target};
use serde_json::Value;
use zeroize::Zeroize;

use crate::prompt::{Answer, PromptKind};
use crate::script::{CliTrust, Word};
use crate::session::{ConnectCtx, given_elsewhere};

/// What a token is asked for: the service it is for (`az account get-access-token --resource`),
/// and the Azure cloud `az` has to be set to for that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Resource {
    /// The resource the token is asked for.
    pub(crate) url: &'static str,
    /// The name `az cloud set --name` takes for its cloud.
    az_cloud: &'static str,
}

/// The names of the public cloud and of Azure in China in `az cloud set --name`.
const PUBLIC_CLOUD: &str = "AzureCloud";
const CHINA_CLOUD: &str = "AzureChinaCloud";

impl Resource {
    /// Azure SQL in the public cloud.
    pub(crate) const SQL: Resource = Resource { url: "https://database.windows.net/", az_cloud: PUBLIC_CLOUD };
    const SQL_GOVERNMENT: Resource = Resource { url: "https://database.usgovcloudapi.net/", az_cloud: "AzureUSGovernment" };
    const SQL_CHINA: Resource = Resource { url: "https://database.chinacloudapi.cn/", az_cloud: CHINA_CLOUD };
    /// The query API of an Application Insights resource in global Azure
    /// (`api.applicationinsights.io`), by the name the tests give it.
    #[cfg(test)]
    pub(crate) const APP_INSIGHTS: Resource = Resource::azure_monitor(AzureTargetKind::App, Cloud::Global);
    /// The query API of a Log Analytics workspace in global Azure (`api.loganalytics.azure.com`),
    /// by the name the tests give it. The two Azure Monitor APIs accept each other's tokens (A1),
    /// but each asks for its own.
    #[cfg(test)]
    pub(crate) const LOG_ANALYTICS: Resource = Resource::azure_monitor(AzureTargetKind::Workspace, Cloud::Global);

    /// The query API of `target`'s kind in `cloud`: the resource core names for it, and the cloud
    /// `az` has to be set to.
    pub(crate) const fn azure_monitor(target: AzureTargetKind, cloud: Cloud) -> Resource {
        Resource { url: target.resource(cloud), az_cloud: az_cloud(cloud) }
    }

    /// Azure Resource Manager in `cloud` ([`Cloud::resource_manager`]), whose token lists the
    /// targets the account can read through Azure Resource Graph (the form's "Find…").
    pub(crate) const fn resource_manager(cloud: Cloud) -> Resource {
        Resource { url: cloud.resource_manager(), az_cloud: az_cloud(cloud) }
    }

    /// Azure SQL's resource for the server named `host`, in the cloud its domain is of. Azure
    /// Government and Azure China have their own; every other name is the public cloud's (a
    /// server reached by another name, behind a jump host, still has its Azure name in `host`).
    pub(crate) fn sql(host: &str) -> Resource {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.ends_with(".usgovcloudapi.net") {
            Resource::SQL_GOVERNMENT
        } else if host.ends_with(".chinacloudapi.cn") {
            Resource::SQL_CHINA
        } else {
            Resource::SQL
        }
    }
}

/// The name `az cloud set --name` takes for `cloud`.
const fn az_cloud(cloud: Cloud) -> &'static str {
    match cloud {
        Cloud::Global => PUBLIC_CLOUD,
        Cloud::China => CHINA_CLOUD,
    }
}

/// How long `az` may take. It is a Python program; it usually answers within a second.
const AZ_TIMEOUT: Duration = Duration::from_secs(30);

/// A token kept is handed out until this long before it runs out, so a login never starts
/// with one about to expire.
const MARGIN_SECS: u64 = 300;

/// A pasted token is used until this long before it runs out: the user cannot get a fresh one
/// without being asked, so it is used for as long as it may.
const PASTED_MARGIN_SECS: u64 = 30;

/// The claims that name the account, in the order they are preferred: a user's sign-in name,
/// then the other names a guest's token may carry, then a service principal's application id.
const NAME_CLAIMS: [&str; 4] = ["upn", "preferred_username", "unique_name", "appid"];

/// An access token and what it says about itself.
#[derive(Clone)]
pub(crate) struct Token {
    pub(crate) secret: Secret,
    /// The account's names, from [`NAME_CLAIMS`]; empty when the claims could not be read.
    names: Vec<String>,
    /// The tenant it is for: its `tid` claim, else what `az` said.
    tenant: Option<String>,
    /// When it runs out (Unix seconds): its `exp` claim, else what `az` said.
    expires: Option<u64>,
}

impl Token {
    /// `secret`, with what its claims say, and `az`'s word for the tenant and the expiry where
    /// the claims do not say.
    pub(crate) fn new(secret: Secret, tenant: Option<String>, expires: Option<u64>) -> Token {
        let c = claims(secret.expose());
        Token { names: c.names, tenant: c.tenant.or(tenant), expires: c.exp.or(expires), secret }
    }

    /// The account the token is for, as far as it says.
    pub(crate) fn account(&self) -> Option<&str> {
        self.names.first().map(String::as_str)
    }

    /// Whether the token is for `account`: one of its names, without case, also with what a
    /// guest's name has before a `#` (`live.com#someone@outlook.com`) left out.
    pub(crate) fn is_for(&self, account: &str) -> bool {
        let account = account.trim();
        self.names.iter().any(|n| n.eq_ignore_ascii_case(account) || n.rsplit_once('#').is_some_and(|(_, a)| a.eq_ignore_ascii_case(account)))
    }

    /// Whether it is still good for a while at `now` (Unix seconds). One whose expiry is not
    /// known is never kept.
    fn good_at(&self, now: u64) -> bool {
        self.expires.is_some_and(|e| e > now.saturating_add(MARGIN_SECS))
    }

    /// Whom the token is for: the account and the tenant, as far as it says.
    pub(crate) fn signed_in(&self) -> crate::SignedIn {
        crate::SignedIn { account: self.account().map(str::to_owned), tenant: self.tenant.clone() }
    }
}

/// What a token's payload says.
#[derive(Debug, Default, PartialEq)]
struct Claims {
    names: Vec<String>,
    tenant: Option<String>,
    exp: Option<u64>,
}

/// The claims of `token`, a JWT: its middle part is base64url JSON. Whatever does not decode
/// gives no claims. The decoded payload is wiped.
fn claims(token: &str) -> Claims {
    let Some(mut bytes) = token.split('.').nth(1).and_then(base64url) else { return Claims::default() };
    let parsed = serde_json::from_slice::<Value>(&bytes);
    bytes.zeroize();
    let Ok(v) = parsed else { return Claims::default() };
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let mut names: Vec<String> = Vec::new();
    for n in NAME_CLAIMS.iter().filter_map(|k| text(k)) {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    Claims { names, tenant: text("tid"), exp: v.get("exp").and_then(Value::as_u64) }
}

/// Decodes base64url without padding (a JWT's parts); padding is taken too.
fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    acc.zeroize();
    Some(out)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn token_error(message: impl Into<String>) -> DbError {
    DbError::new(Stage::Token, message)
}

/// The Azure CLI that Entra logins run: the path the settings give, else `az` on `PATH`.
#[derive(Clone)]
pub(crate) struct AzCli {
    program: PathBuf,
    /// Whether the path came from the settings, which the message for a missing `az` names. Such
    /// a program runs only once the user let it ([`AzCli::allowed`]).
    configured: bool,
    /// The user's word on it.
    trust: CliTrust,
    /// How long it may take: [`AZ_TIMEOUT`], shorter in tests.
    timeout: Duration,
    /// Where the folders of the clouds other than global Azure are
    /// ([`EngineOptions::azure_cli_dir`](crate::EngineOptions::azure_cli_dir)).
    clouds: PathBuf,
}

/// That the Azure CLI may run ([`AzCli::allowed`]): each of its runs takes one.
#[derive(Clone, Copy)]
pub(crate) struct Allowed(());

impl AzCli {
    /// The CLI of the setting `[azure] cli` (`~` allowed), which runs once the user let it by
    /// `trust`; empty or `None` looks on `PATH`. The clouds other than global Azure get their
    /// folders in `clouds`.
    pub(crate) fn new(setting: Option<&str>, clouds: PathBuf, trust: CliTrust) -> AzCli {
        let (program, configured) = match setting.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => (kvero_platform::paths::expand_tilde(p), true),
            // On Windows `az` is a batch file, which a bare name does not find.
            None => (kvero_platform::process::script_command("az"), false),
        };
        AzCli { program, configured, trust, timeout: AZ_TIMEOUT, clouds }
    }

    /// Whether `az` may run: the one on `PATH` always, the one the settings name once the user
    /// let it, which this may ask ([`CliTrust`]). One that is not there is told as missing, not
    /// asked about.
    pub(crate) async fn allowed(&self) -> Result<Allowed, DbError> {
        if !self.configured {
            return Ok(Allowed(()));
        }
        if self.program.is_absolute() && matches!(self.program.try_exists(), Ok(false)) {
            return Err(self.not_started(&std::io::ErrorKind::NotFound.into()));
        }
        match self.trust.word(&self.program.to_string_lossy()).await {
            Word::Run => Ok(Allowed(())),
            Word::DontRun => {
                Err(token_error(format!("the Azure CLI at {} (the setting [azure] cli in settings.toml) was not allowed to run", self.program.display())))
            }
            Word::NotAsked => Err(token_error(
                "the Azure CLI that settings.toml names ([azure] cli) has not been allowed to run yet: open the connection in Kvero once to allow it",
            )),
        }
    }

    /// The folder `az` keeps its configuration and sign-in in for `resource`'s cloud, when that
    /// is not global Azure: one of Kvero's own for the cloud, which `az` takes from
    /// `AZURE_CONFIG_DIR`. `az` signs in to one cloud at a time in a folder, so the user's own
    /// (`~/.azure`) stays global Azure's, as `az` finds it without Kvero.
    fn config_dir(&self, resource: Resource) -> Option<PathBuf> {
        (resource.az_cloud != PUBLIC_CLOUD).then(|| self.clouds.join(resource.az_cloud))
    }

    /// How the user signs `az` in for `resource` and `tenant`, as a message says it after "run":
    /// `az login`, and for a cloud other than global Azure the folder to run it with. That
    /// folder's configuration names its cloud ([`prepare`]), so `az login` there signs in to it.
    pub(crate) fn sign_in(&self, resource: Resource, tenant: Option<&str>) -> String {
        let login = match tenant {
            Some(t) => format!("`az login --tenant {t}`"),
            None => "`az login`".to_string(),
        };
        match self.config_dir(resource) {
            Some(dir) => format!("{login} with AZURE_CONFIG_DIR set to {}", dir.display()),
            None => login,
        }
    }

    /// A fresh token for `resource` from `az`, for `tenant` when given (else for the tenant of
    /// `az`'s default subscription).
    #[cfg(test)]
    pub(crate) async fn token(&self, resource: Resource, tenant: Option<&str>) -> Result<Token, DbError> {
        self.token_for(self.allowed().await?, resource, tenant, None).await
    }

    /// A fresh token for `resource` from `az`, asked by `subscription` when given, which brings
    /// the account `az` keeps for it and its tenant; else by `tenant`, which `az` answers for
    /// the account of its default subscription; else for the tenant of that subscription. `az`
    /// takes one of `--subscription` and `--tenant`, never both.
    async fn token_for(&self, allowed: Allowed, resource: Resource, tenant: Option<&str>, subscription: Option<&str>) -> Result<Token, DbError> {
        if let Some(s) = subscription
            && !valid_guid(s)
        {
            return Err(token_error(format!("the subscription \"{s}\" is not a subscription's ID (a GUID)")));
        }
        // Also beside a subscription, where it is no argument of this run: a message names it in
        // the `az login` the user is told to run.
        if let Some(t) = tenant
            && !valid_tenant(t)
        {
            return Err(token_error(format!("the tenant \"{t}\" is not a domain or a GUID (letters, digits, '.' and '-' only)")));
        }
        let mut args = vec!["account", "get-access-token", "--resource", resource.url, "--output", "json"];
        match (subscription, tenant) {
            (Some(s), _) => args.extend(["--subscription", s]),
            (None, Some(t)) => args.extend(["--tenant", t]),
            (None, None) => {}
        }
        let shown = format!("az account get-access-token --resource {}", resource.url);
        let stdout = self.run(allowed, &args, resource, tenant, &shown).await?;
        answer(&stdout)
    }

    /// The subscriptions and tenants `az` is signed in to in `cloud`, from `az account list`,
    /// which reads `az`'s own profile file and needs no network. Signed out, it prints `[]`.
    pub(crate) async fn accounts(&self, cloud: Cloud) -> Result<kvero_core::config::azure::AzAccounts, DbError> {
        let resource = Resource::resource_manager(cloud);
        let stdout = self.run(self.allowed().await?, &["account", "list", "--output", "json"], resource, None, "az account list").await?;
        crate::azure_view::read_accounts(&stdout, cloud)
    }

    /// Runs `az` with `args` for `resource`'s cloud: a fixed argument list, no terminal, the
    /// time limit, the process group ended on a cancel; its stdout on success, else the error
    /// its stderr picks. `shown` is the command a message tells the user to run in a terminal.
    async fn run(&self, _: Allowed, args: &[&str], resource: Resource, tenant: Option<&str>, shown: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, DbError> {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(args);
        let dir = self.config_dir(resource);
        if let Some(dir) = &dir {
            prepare(dir, resource.az_cloud)
                .map_err(|e| token_error(format!("the Azure CLI's folder for {} could not be made at {}: {e}", resource.az_cloud, dir.display())))?;
            // The cloud also by name, so that this run asks that cloud whatever the folder's
            // configuration came to say since.
            cmd.env("AZURE_CONFIG_DIR", dir).env("AZURE_CLOUD_NAME", resource.az_cloud);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        kvero_platform::process::hide_console(&mut cmd);
        kvero_platform::process::own_group(&mut cmd);
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| self.not_started(&e))?;
        // Ends what `az` started unless it ran to its end: when it runs out of time, and when
        // this future is dropped meanwhile (a cancel). `AzRun` owns `child` so its `Drop`
        // ends the group before `child` is dropped/reaped (avoiding PID reuse).
        let group = child.id().map(kvero_platform::process::ProcessGroup::of);
        let mut run = AzRun(child, group);
        let mut out_pipe = run.0.stdout.take();
        let mut err_pipe = run.0.stderr.take();
        let mut stdout = zeroize::Zeroizing::new(Vec::new());
        let mut stderr = zeroize::Zeroizing::new(Vec::new());
        let wait = async {
            use tokio::io::AsyncReadExt;
            let read_out = async {
                if let Some(p) = &mut out_pipe {
                    p.read_to_end(&mut stdout).await?;
                }
                Ok::<(), std::io::Error>(())
            };
            let read_err = async {
                if let Some(p) = &mut err_pipe {
                    p.read_to_end(&mut stderr).await?;
                }
                Ok::<(), std::io::Error>(())
            };
            let (ro, re, status) = tokio::join!(read_out, read_err, run.0.wait());
            ro?;
            re?;
            status
        };
        let status = match tokio::time::timeout(self.timeout, wait).await {
            Err(_) => return Err(token_error(format!("the Azure CLI (az) did not answer within {} s", self.timeout.as_secs()))),
            Ok(Err(e)) => return Err(token_error(format!("the Azure CLI (az) could not be run: {e}"))),
            Ok(Ok(status)) => status,
        };
        if status.success() { Ok(stdout) } else { Err(self.failure(&stderr, status, resource, tenant, dir.as_deref(), shown)) }
    }

    /// The error for an `az` that ended with `status`, run in `dir` when not the user's own
    /// folder. Its stderr picks the message and is not part of it: only an `AADSTS` code is
    /// taken over, which is safe to show and what the user or their admin looks up.
    fn failure(&self, stderr: &[u8], status: ExitStatus, resource: Resource, tenant: Option<&str>, dir: Option<&Path>, shown: &str) -> DbError {
        let sign_in = self.sign_in(resource, tenant);
        match (aadsts(stderr), contains(stderr, b"az login")) {
            (Some(code), _) => {
                let at = tenant.map(|t| format!(", tenant {t}")).unwrap_or_default();
                token_error(format!("the Azure CLI could not get a token ({code}{at}): run {sign_in}, then try again"))
            }
            (None, true) => {
                let to = if dir.is_some() { format!(" to {}", resource.az_cloud) } else { String::new() };
                token_error(format!("the Azure CLI is not signed in{to}: run {sign_in}, then try again"))
            }
            (None, false) => {
                let code = status.code().map(|c| format!("exit code {c}")).unwrap_or_else(|| "ended by a signal".to_string());
                let with = dir.map(|d| format!(" with AZURE_CONFIG_DIR set to {}", d.display())).unwrap_or_default();
                token_error(format!("the Azure CLI failed ({code}); `{shown}`{with} in a terminal shows why"))
            }
        }
    }

    /// The error for an `az` that could not be started.
    fn not_started(&self, e: &std::io::Error) -> DbError {
        if e.kind() == std::io::ErrorKind::NotFound {
            if self.configured {
                return token_error(format!("the Azure CLI was not found at {} (the setting [azure] cli in settings.toml)", self.program.display()));
            }
            return token_error("the Azure CLI (az) is not installed or not on PATH; install it, or give its path in settings.toml ([azure] cli)");
        }
        token_error(format!("the Azure CLI ({}) could not be started: {e}", self.program.display()))
    }
}

/// Owns a spawned `az` child (`own_group`) and its group (on Windows a job object) so that
/// when dropped before `wait()` finishes (on timeout or cancel), `Drop` kills its whole process
/// group *before* `tokio::process::Child` drops and hands the leader to the orphan reaper. Once
/// `wait()` finishes, `self.0.id()` is `None` and `Drop` leaves the system alone.
///
/// A run shared by several callers ([`Entra::run_az`]) is ended at the first cancel all the
/// same: it belongs to the caller that started it, whose future drops `az` itself with it, so
/// nobody can take its answer any more; a caller still waiting then starts a run of its own
/// (tokio's `OnceCell`).
struct AzRun(tokio::process::Child, Option<kvero_platform::process::ProcessGroup>);

impl Drop for AzRun {
    fn drop(&mut self) {
        if self.0.id().is_some()
            && let Some(group) = &self.1
        {
            group.end();
        }
    }
}

/// The token in `az`'s JSON answer: `accessToken`, with `tenant` and `expires_on` for when the
/// token's own claims do not say.
fn answer(stdout: &[u8]) -> Result<Token, DbError> {
    let unexpected = || token_error("the Azure CLI's answer is not the JSON expected (accessToken missing)");
    let Ok(mut v) = serde_json::from_slice::<Value>(stdout) else { return Err(unexpected()) };
    // Moved out of the JSON into the secret, not copied.
    let secret = match v.get_mut("accessToken").map(Value::take) {
        Some(Value::String(s)) if !s.is_empty() => Secret::new(s),
        _ => return Err(unexpected()),
    };
    let tenant = v.get("tenant").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    // Unix seconds; a number in some versions, a string in others. Older ones have only
    // `expiresOn`, in local time, which is not read.
    let expires = v.get("expires_on").and_then(|e| e.as_u64().or_else(|| e.as_str().and_then(|s| s.trim().parse().ok())));
    Ok(Token::new(secret, tenant, expires))
}

/// Makes `dir`, the Azure CLI's folder for `cloud`, for the user alone (it will hold the
/// sign-in's tokens), and when it has no configuration yet one that names `cloud`, as
/// `az cloud set --name <cloud>` writes it: so that the user's `az login` in it signs in to
/// that cloud. A configuration that is there already is left as it is.
fn prepare(dir: &Path, cloud: &str) -> std::io::Result<()> {
    use std::io::Write;
    kvero_platform::paths::create_private_dir(dir)?;
    match kvero_platform::paths::create_private_file(&dir.join("config")) {
        Ok(mut f) => f.write_all(format!("[cloud]\nname = {cloud}\n").as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// The first `AADSTS<digits>` code in `text`.
fn aadsts(text: &[u8]) -> Option<String> {
    const MARK: &[u8] = b"AADSTS";
    let mut from = 0;
    while let Some(i) = find(&text[from..], MARK) {
        let start = from + i + MARK.len();
        let digits = text[start..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            return Some(format!("AADSTS{}", String::from_utf8_lossy(&text[start..start + digits])));
        }
        from = start;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    find(hay, needle).is_some()
}

/// Which token a connection needs: for what resource and tenant, the account it has to be for
/// when the profile names one, and the subscription `az` is asked by when it names one. A
/// session that asks again for every request (Azure Monitor Logs) keeps it.
#[derive(Clone, Debug)]
pub(crate) struct TokenFor {
    pub(crate) resource: Resource,
    /// Passed to `az` as `--tenant` unless there is a subscription; none: the tenant of `az`'s
    /// default subscription. A GUID is checked against the token's tenant.
    pub(crate) tenant: Option<String>,
    /// Checked against the token's names.
    pub(crate) account: Option<String>,
    /// Passed to `az` as `--subscription`: `az` cannot be told the account, only a subscription,
    /// which brings the account it keeps for it (PLAN-AZURE-VIEW section 4).
    pub(crate) subscription: Option<String>,
}

impl TokenFor {
    /// A token for `resource` with `conn`'s tenant, account and subscription; blank ones are
    /// none.
    pub(crate) fn of(conn: &Connection, resource: Resource) -> TokenFor {
        let field = |f: &Option<String>| f.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
        TokenFor { resource, tenant: field(&conn.tenant), account: field(&conn.account), subscription: field(&conn.subscription) }
    }

    /// Where the token is kept: by resource, and by the tenant and account where it names an
    /// account, whatever subscription asked (every subscription of that account in that tenant
    /// can use it); an account without a tenant goes by its subscription too, as the subscription
    /// then decides the tenant of the token; else by the subscription and the tenant it was
    /// checked for; else by the tenant (no tenant is one too). Without case. Two connects for two
    /// accounts so never share a token, nor do two for subscriptions that could be of two
    /// tenants, nor two that name two tenants.
    fn key(&self) -> String {
        let low = |s: &Option<String>| s.as_deref().unwrap_or_default().trim().to_ascii_lowercase();
        let url = self.resource.url;
        match (&self.account, &self.subscription) {
            (Some(_), Some(_)) if low(&self.tenant).is_empty() => format!("{url} subscription {} account {}", low(&self.subscription), low(&self.account)),
            (Some(_), _) => format!("{url} tenant {} account {}", low(&self.tenant), low(&self.account)),
            (None, Some(_)) => format!("{url} subscription {} tenant {}", low(&self.subscription), low(&self.tenant)),
            (None, None) => format!("{url} tenant {}", low(&self.tenant)),
        }
    }

    /// Which run of `az` a caller waits for: one for its key that asks the same way. Asked by
    /// tenant, `az` answers for its default subscription's account and not for the one the key
    /// names, so a caller with a subscription must not take that run's refusal for its own.
    fn run_key(&self) -> String {
        let by = if self.subscription.is_some() { "subscription" } else { "tenant" };
        format!("{} by {by}", self.key())
    }
}

/// How Entra logins get their tokens: the tokens the engine keeps for all its connections, and
/// the Azure CLI that gives new ones (the setting `[azure] cli` as the connect found it). Every
/// connect gets one ([`ConnectCtx::entra`]); a session that asks for tokens later keeps a copy.
#[derive(Clone)]
pub(crate) struct Entra {
    pub(crate) tokens: Arc<Tokens>,
    pub(crate) cli: AzCli,
}

/// The tokens Entra logins got, kept in memory until shortly before they run out, so that ten
/// connections to one tenant run `az` once. One per [`TokenFor::key`] asked for; each run of
/// `az` replaces it. What is kept is asked for through [`Entra`].
#[derive(Default)]
pub(crate) struct Tokens {
    kept: Mutex<HashMap<String, Token>>,
    /// The run of `az` going on for each [`TokenFor::run_key`]: connections that ask meanwhile
    /// (the tabs of a restored session) wait for that one run and take its answer, a failure
    /// too, instead of each starting `az` after the other.
    running: Mutex<HashMap<String, Arc<Run>>>,
    /// For each key, a hash of the token the server last refused for being the
    /// token it is ([`Entra::refused`]). `az` has a cache of its own and may hand that token
    /// out again; while it does, the token is not sent. Only a hash is kept, not the token.
    refused: Mutex<HashMap<String, u64>>,
    /// The key of those hashes, random for each start of the app.
    hasher: RandomState,
    /// The tokens pasted for `entra-token` connections, by the connection's id, with the server
    /// each was pasted for; `None` where the one pasted ran out or was refused, so the next
    /// question can say so.
    pasted: Mutex<HashMap<String, (Option<Token>, Target)>>,
}

/// What is there of a token pasted for a connection ([`Tokens::pasted`]).
#[derive(Default)]
struct Pasted {
    /// The token, when it is good and may go where the login goes.
    token: Option<Token>,
    /// One was pasted before that ran out or was refused.
    again: bool,
    /// One that is good was pasted for another server.
    moved: Option<Moved>,
}

impl Entra {
    /// The token an Entra login to Azure SQL starts with (PLAN-ENTRA.md): for an `entra-cli`
    /// connection the Azure CLI's for the cloud of its host, kept unless `ctx` asks for a fresh
    /// one; for an `entra-token` connection the token a connection test was given, else the one
    /// pasted for the connection while it is good, at Azure SQL's own servers and the one it was
    /// pasted for, else one the user is asked to paste now,
    /// which is kept for the connection ([`ConnectCtx::kept_id`]; a test that keeps nothing
    /// does not keep it).
    pub(crate) async fn login_token(ctx: &ConnectCtx, conn: &Connection) -> Result<Token, DbError> {
        debug_assert!(conn.auth().is_entra());
        let entra = &ctx.entra;
        match conn.auth() {
            DbAuth::EntraCli => entra.for_connection(conn, ctx.purpose.fresh_token()).await,
            DbAuth::EntraToken => {
                // A connection test's pasted token is the test's alone.
                if let Some(pasted) = ctx.purpose.password() {
                    let trimmed = pasted.expose().trim();
                    return if trimmed.is_empty() { Err(token_error("no token was given")) } else { Ok(Token::new(Secret::new(trimmed), None, None)) };
                }
                let kept_id = ctx.kept_id(conn);
                let to = Target::entra(conn);
                let Pasted { token, again, moved } = entra.tokens.pasted(kept_id, &to);
                if let Some(t) = token {
                    return Ok(t);
                }
                let place = Place { target: to.clone(), moved };
                if place.moved.is_some() && !ctx.purpose.asks_moved() {
                    return Err(given_elsewhere(Stage::Token, &place, "pasted token"));
                }
                let kind = PromptKind::EntraToken { connection: kept_id.map(str::to_string), name: conn.name.clone(), again, place: Box::new(place) };
                match ctx.prompts.ask(kind).await {
                    Answer::Secret { secret, .. } if !secret.expose().trim().is_empty() => {
                        let t = Token::new(Secret::new(secret.expose().trim()), None, None);
                        entra.tokens.keep_pasted(kept_id, t.clone(), to);
                        Ok(t)
                    }
                    _ => Err(token_error("no token was given")),
                }
            }
            _ => Err(token_error("the connection does not use an Entra ID login")),
        }
    }

    /// After the server refused the token an Entra login of `conn` sent: for an `entra-cli`
    /// connection a fresh token from the Azure CLI, which is kept in its place. A pasted token
    /// has no source of fresh ones: the one kept for connection `kept` is forgotten, so the next
    /// login asks for another, and there is none to try now. A connection test's typed token
    /// was never kept (`kept` is none then), and leaves the kept one alone.
    pub(crate) async fn renew(&self, conn: &Connection, kept: Option<&str>) -> Result<Option<Token>, DbError> {
        if conn.auth() == DbAuth::EntraCli {
            return self.for_connection(conn, true).await.map(Some);
        }
        if let Some(id) = kept {
            self.tokens.forget_pasted(id);
        }
        Ok(None)
    }

    /// A token for `conn`, an `entra-cli` connection to Azure SQL, for the cloud of its host
    /// (see [`Entra::token`]). `fresh` always runs `az`: a connection test, a token the server
    /// refused.
    async fn for_connection(&self, conn: &Connection, fresh: bool) -> Result<Token, DbError> {
        debug_assert_eq!(conn.auth(), DbAuth::EntraCli);
        let resource = Resource::sql(conn.host.as_deref().unwrap_or_default());
        self.token(&TokenFor::of(conn, resource), fresh).await
    }

    /// A token for `want`: the one kept for its key while it is good for a while yet
    /// ([`MARGIN_SECS`]) and is for its account, if it names one; else a fresh one from the
    /// Azure CLI, checked and kept in its place. `fresh` always runs `az` (or waits for
    /// the run going on). A token for another account than `want`'s is an error, and so is the
    /// token the server refused when `az` hands it out again ([`Entra::refused`]): it is not
    /// sent a second time, and the user is told to sign in again.
    ///
    /// Azure Monitor Logs asks before every request, so a token close to its expiry is renewed
    /// before it is sent.
    pub(crate) async fn token(&self, want: &TokenFor, fresh: bool) -> Result<Token, DbError> {
        let key = want.key();
        if !fresh && let Some(t) = self.tokens.kept_for(&key, want.account.as_deref()) {
            return Ok(t);
        }
        let token = self.run_az(want, &key).await?;
        if self.tokens.was_refused(&key, &token.secret) {
            return Err(token_error(format!(
                "the Azure CLI hands out the token that was refused before: run {}, then try again",
                self.cli.sign_in(want.resource, want.tenant.as_deref())
            )));
        }
        Ok(token)
    }

    /// After the server refused `refused` for being the token it is (Azure Monitor's 401 and
    /// 403 for a token, `PLAN-APPINSIGHTS.md` section 4): it is no longer kept, and `az` runs
    /// once more. `az` has a cache of its own and may hand out the same token again; that one
    /// is not sent a second time, nor kept: `None`, and the refusal stands, also for the
    /// requests after this one until `az` hands out another token ([`Entra::token`]). When
    /// another caller has replaced the refused token meanwhile, the good one is taken without
    /// running `az`.
    ///
    /// SQL logins do not come here: a refused SQL login can also mean an account without a
    /// user in the database, so they keep what `az` answers ([`Entra::renew`]), and `login`
    /// compares it with the refused one.
    pub(crate) async fn refused(&self, want: &TokenFor, refused: &Secret) -> Result<Option<Token>, DbError> {
        self.refuse(want, refused);
        let key = want.key();
        if let Some(t) = self.tokens.kept_for(&key, want.account.as_deref()) {
            return Ok(Some(t));
        }
        let token = self.run_az(want, &key).await?;
        if self.tokens.was_refused(&key, &token.secret) {
            return Ok(None);
        }
        Ok(Some(token))
    }

    /// Whether `token` is for `want`: its tenant (the `tid` claim, else `az`'s word) the tenant
    /// `want` names when that is a GUID, and its account the account `want` names. A token that
    /// is not is an error, and is not kept.
    fn check(&self, token: &Token, want: &TokenFor) -> Result<(), DbError> {
        if let Some(tenant) = want.tenant.as_deref().filter(|t| valid_guid(t))
            && let Some(tid) = token.tenant.as_deref()
            && !tid.trim().eq_ignore_ascii_case(tenant)
        {
            return Err(token_error(format!(
                "the Azure CLI gave a token of tenant {tid}, the connection is for tenant {tenant}: run {}, then try again",
                self.cli.sign_in(want.resource, Some(tenant))
            )));
        }
        let Some(account) = want.account.as_deref() else { return Ok(()) };
        match token.account() {
            None => Err(token_error(format!(
                "the token from the Azure CLI does not say whose it is, so it cannot be checked against the account {account}; \
                 leave the connection's account empty to connect anyway"
            ))),
            Some(_) if token.is_for(account) => Ok(()),
            // Asked by tenant, `az` answers for the account of its default subscription.
            Some(who) if want.subscription.is_none() && want.tenant.is_some() => Err(token_error(format!(
                "the Azure CLI answers for {who}, the account of its default subscription, and the connection expects {account}: \
                 make one of {account}'s subscriptions the default with `az account set --subscription <its ID>`, or sign in as {account} with {}",
                self.cli.sign_in(want.resource, want.tenant.as_deref())
            ))),
            Some(who) => Err(token_error(format!(
                "the Azure CLI is signed in as {who}, the connection expects {account}: sign in as {account} with {}, \
                 or change the connection's account",
                self.cli.sign_in(want.resource, want.tenant.as_deref())
            ))),
        }
    }

    /// Notes that the server refused `refused` for being the token it is, without asking `az`
    /// for another: it is no longer kept, and while `az` hands it out again it is not sent
    /// ([`Entra::token`]). For the token [`Entra::refused`] gave, refused in its turn: the
    /// request is not tried a third time, and the next one does not send it again.
    pub(crate) fn refuse(&self, want: &TokenFor, refused: &Secret) {
        let key = want.key();
        let tokens = &self.tokens;
        tokens.refused.lock().unwrap().insert(key.clone(), tokens.hash(refused));
        let mut kept = tokens.kept.lock().unwrap();
        if kept.get(&key).is_some_and(|t| t.secret == *refused) {
            kept.remove(&key);
        }
    }

    /// A token from the Azure CLI for `want`, whose key is `key`: from the run of `az` going on
    /// for it ([`TokenFor::run_key`]) if there is one, else from a new run. Callers that ask meanwhile take that
    /// run's answer, a failure too, so a failing `az` fails them all at once instead of each
    /// running it after the other. A new token is checked against `want` ([`Entra::check`])
    /// before it is kept, and kept unless it is the refused one.
    async fn run_az(&self, want: &TokenFor, key: &str) -> Result<Token, DbError> {
        // Before the run that callers share: an MCP tab's, which may not ask the user, must not
        // answer for a tab's that may.
        let allowed = self.cli.allowed().await?;
        let tokens = &self.tokens;
        let run_key = want.run_key();
        let run = tokens.running.lock().unwrap().entry(run_key.clone()).or_default().clone();
        let answer = run
            .get_or_init(|| async {
                let answer = self.cli.token_for(allowed, want.resource, want.tenant.as_deref(), want.subscription.as_deref()).await;
                let answer = answer.and_then(|t| self.check(&t, want).map(|()| t));
                if let Ok(t) = &answer
                    && !tokens.was_refused(key, &t.secret)
                {
                    // `az` hands out another token: the refusal is over.
                    tokens.refused.lock().unwrap().remove(key);
                    tokens.kept.lock().unwrap().insert(key.to_string(), t.clone());
                }
                answer
            })
            .await
            .clone();
        // The run is over: whoever asks next starts a new one.
        let mut running = tokens.running.lock().unwrap();
        if running.get(&run_key).is_some_and(|r| Arc::ptr_eq(r, &run)) {
            running.remove(&run_key);
        }
        answer
    }
}

/// One run of `az` for a resource and tenant, and its answer once it came: what the callers
/// that asked while it ran share.
type Run = tokio::sync::OnceCell<Result<Token, DbError>>;

impl Tokens {
    /// Whether `secret` is the token the server last refused under `key`.
    fn was_refused(&self, key: &str, secret: &Secret) -> bool {
        self.refused.lock().unwrap().get(key).is_some_and(|h| *h == self.hash(secret))
    }

    /// A hash of `secret` under this app's random key, by which a refused token is known
    /// again without keeping it.
    fn hash(&self, secret: &Secret) -> u64 {
        self.hasher.hash_one(secret.expose())
    }

    /// The token kept under `key`, while it is good for a while yet and is for `account`.
    fn kept_for(&self, key: &str, account: Option<&str>) -> Option<Token> {
        self.kept.lock().unwrap().get(key).filter(|t| t.good_at(now()) && account.is_none_or(|a| t.is_for(a))).cloned()
    }

    /// The token pasted for connection `id`, whose login goes to `to` now, while it is good:
    /// until shortly before its expiry, or for as long as the app runs when it does not say. One
    /// that ran out is dropped. One pasted for another server is handed out only where `to` is
    /// one of Azure SQL's own. With no id (a connection test that keeps nothing, or a connection
    /// without one) none is looked up.
    fn pasted(&self, id: Option<&str>, to: &Target) -> Pasted {
        let mut pasted = self.pasted.lock().unwrap();
        let Some((entry, given)) = id.and_then(|id| pasted.get_mut(id)) else { return Pasted::default() };
        match entry.as_ref().filter(|t| t.expires.is_none_or(|e| e > now().saturating_add(PASTED_MARGIN_SECS))) {
            Some(t) if to.is_azure_sql() || given.fits(to) => Pasted { token: Some(t.clone()), ..Pasted::default() },
            Some(_) => Pasted { moved: Some(Moved { from: Some(given.clone()) }), ..Pasted::default() },
            None => {
                *entry = None;
                Pasted { again: true, ..Pasted::default() }
            }
        }
    }

    /// Keeps `token`, pasted for connection `id` and the server `to`; with none (a connection
    /// test that keeps nothing) it is not kept.
    fn keep_pasted(&self, id: Option<&str>, token: Token, to: Target) {
        if let Some(id) = id {
            self.pasted.lock().unwrap().insert(id.to_string(), (Some(token), to));
        }
    }

    /// Forgets the token pasted for connection `id`: the server refused it.
    fn forget_pasted(&self, id: &str) {
        if let Some((entry, _)) = self.pasted.lock().unwrap().get_mut(id) {
            *entry = None;
        }
    }
}

#[cfg(test)]
mod tests;
