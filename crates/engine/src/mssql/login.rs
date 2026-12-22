//! Connecting to SQL Server and logging in ([`connect`]): who logs in (a SQL login, the Windows
//! user, an Entra ID account by its token), the TLS the login goes over, and what the server's
//! refusals mean for the user.

use std::sync::Arc;

use kvero_core::config::{Connection, DbAuth, Port, TlsMode};
use kvero_core::driver::{Blocked, DbError, Stage};
use kvero_core::secrets::Secret;
use kvero_platform::sspi::{self, Negotiate};
#[cfg(feature = "legacy-tls")]
use openssl::ssl::SslConnector;
use rustls::ClientConfig;
use tiberius::{AuthMethod, Client, EncryptionLevel, SspiContext, SspiFuture, SspiStep};
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::response::tds_error;
use super::{MssqlSession, TdsClient, browser};
use crate::entra::Entra;
use crate::login::{self, Login, Refusal};
use crate::prompt::{Answer, PromptKind};
use crate::session::{ConnectCtx, Route, Transport, open_transport, route};
use crate::tls;
use crate::watch::{Watch, watch};

/// SQL Server's "Login failed for user".
const LOGIN_FAILED: u32 = 18456;

/// Azure SQL: the server's firewall does not let the client's address in.
const FIREWALL: u32 = 40615;

/// Azure SQL: the database is not available right now. A paused serverless database answers it
/// after holding the login about 15 s, while it wakes (E1).
const NOT_AVAILABLE: u32 = 40613;

/// One login attempt over the stream, watched for its end.
struct MsLogin<'a> {
    conn: &'a Connection,
    /// The connection id what the user answers is kept under (see [`ConnectCtx::kept_id`]).
    kept: Option<&'a str>,
    route: &'a Route,
    host: &'a str,
    port: u16,
    /// The named instance, which the server is asked to confirm.
    instance: Option<&'a str>,
    /// Who logs in: a SQL login by its name, the Windows user this process runs as, or an
    /// Entra ID account by its token.
    login: Who<'a>,
    /// For an Entra login: whom its token is for, and how to get a fresh one.
    entra: Option<EntraLogin<'a>>,
    tls_config: Arc<ClientConfig>,
    /// The encryption asked for; `prefer` turns it off for a server that cannot encrypt.
    level: EncryptionLevel,
    /// The handshake goes through OpenSSL with outdated TLS allowed: the profile says so, or the
    /// user allowed it for this login after the server refused the `rustls` one. Never in a
    /// build without `legacy-tls`.
    legacy: bool,
    /// The OpenSSL connector, made for the first attempt that needs it.
    #[cfg(feature = "legacy-tls")]
    connector: Option<SslConnector>,
}

/// Who a SQL Server login is.
#[derive(Clone, Copy)]
enum Who<'a> {
    /// A SQL login: this user, with the password of the attempt.
    Sql(&'a str),
    /// The Windows user this process runs as, signed in by Windows (no password), where the
    /// system has such a login ([`sspi::AVAILABLE`]).
    Windows,
    /// A Microsoft Entra ID account: the token goes where the password would.
    Entra,
}

/// The Windows user's security context, as `tiberius` asks for it: Negotiate, so Kerberos where
/// the server's SPN gets a ticket, NTLM otherwise. Each step runs on the blocking pool, as
/// Kerberos may wait on a domain controller it cannot reach (off the VPN, for many seconds),
/// and the core thread runs every session. Making the context (`Negotiate::new`) does not leave
/// the machine, so it runs where it is asked for.
struct WindowsLogin(Option<Negotiate>);

impl SspiContext for WindowsLogin {
    fn step(&mut self, input: Option<Vec<u8>>) -> SspiFuture<'_> {
        Box::pin(async move {
            // Out while it is on the blocking pool; a step whose login was given up (its time
            // limit) never puts it back, and the login has ended with it.
            let mut negotiate = self.0.take().ok_or_else(|| std::io::Error::other("the Windows login's security context is gone"))?;
            let (negotiate, step) = tokio::task::spawn_blocking(move || {
                let step = negotiate.step(input.as_deref());
                (negotiate, step)
            })
            .await
            .map_err(std::io::Error::other)?;
            self.0 = Some(negotiate);
            let step = step?;
            Ok(SspiStep { token: step.token, awaits_proof: step.awaits_proof })
        })
    }
}

/// What an Entra login knows besides its token.
struct EntraLogin<'a> {
    /// Whom the token is for, for the message when the server refuses it.
    who: crate::SignedIn,
    /// Where a fresh token comes from after a refusal ([`Entra::renew`]).
    entra: &'a Entra,
}

impl Who<'_> {
    /// How `tiberius` logs in as this, with `password` for a SQL login.
    fn method(self, password: Option<&Secret>) -> AuthMethod {
        match self {
            Who::Sql(user) => AuthMethod::sql_server(user, password.map(|p| p.expose()).unwrap_or("")),
            Who::Windows => AuthMethod::sspi(|spn| Ok(Box::new(WindowsLogin(Some(Negotiate::new(spn)?))) as Box<dyn SspiContext>)),
            // `aad_token` keeps its own copy, which wipes itself.
            Who::Entra => AuthMethod::aad_token(password.map(|p| p.expose()).unwrap_or("")),
        }
    }
}

/// Who logs in to `conn`: its Windows login, or its SQL login, which needs a user. A Windows
/// login fails here on a system without SSPI.
fn who(conn: &Connection) -> Result<Who<'_>, DbError> {
    match conn.auth() {
        DbAuth::Windows if sspi::AVAILABLE => Ok(Who::Windows),
        DbAuth::Windows => {
            Err(DbError::new(Stage::Login, "a Windows login (auth = \"windows\") is made only where Kvero runs on Windows; use a SQL login here"))
        }
        DbAuth::EntraCli | DbAuth::EntraToken => Ok(Who::Entra),
        DbAuth::Sql => conn
            .user
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(Who::Sql)
            .ok_or_else(|| DbError::new(Stage::Login, "no user given (a SQL login needs one; or choose the Windows login)")),
    }
}

impl MsLogin<'_> {
    /// Sets the handshake of the next attempt: through OpenSSL with outdated TLS allowed, else
    /// through `rustls`.
    fn handshake(&mut self, cfg: &mut tiberius::Config) -> Result<(), DbError> {
        #[cfg(feature = "legacy-tls")]
        if self.legacy {
            cfg.openssl_connector(self.connector()?);
            return Ok(());
        }
        cfg.rustls_client_config(self.tls_config.clone());
        Ok(())
    }

    /// The OpenSSL connector, checking the certificate as the profile's mode says.
    #[cfg(feature = "legacy-tls")]
    fn connector(&mut self) -> Result<SslConnector, DbError> {
        if let Some(c) = &self.connector {
            return Ok(c.clone());
        }
        let c = tls::legacy_connector(self.conn.tls() == TlsMode::Verify, self.conn.tls_ca.as_deref())?;
        self.connector = Some(c.clone());
        Ok(c)
    }
}

/// The error of a handshake the server refused, in a build without `legacy-tls`: the server may
/// know only outdated TLS, which this build cannot speak. Nothing is asked, as allowing it would
/// change nothing.
fn without_legacy_tls(mut error: DbError) -> DbError {
    error.message = format!(
        "{}: the server may know only outdated TLS (TLS 1.0 or 1.1), which this build of Kvero leaves out; a build with the legacy-tls feature can connect to it",
        error.message
    );
    error
}

impl Login for MsLogin<'_> {
    type Way = (Transport, Watch);
    type Client = (TdsClient, Watch);

    async fn open(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<(Transport, Watch), DbError> {
        let (watched, link) = watch(open_transport(self.route, self.host, self.port, progress).await?);
        Ok((Box::new(watched), link))
    }

    async fn attempt(&mut self, way: (Transport, Watch), password: Option<&Secret>) -> Result<(TdsClient, Watch), Refusal> {
        let (transport, link) = way;
        let mut cfg = tiberius::Config::new();
        cfg.host(self.host);
        cfg.port(self.port);
        if let Some(i) = self.instance {
            cfg.instance_name(i);
        }
        if let Some(db) = self.conn.database.as_deref().filter(|d| !d.is_empty()) {
            cfg.database(db);
        }
        cfg.application_name("Kvero");
        cfg.encryption(self.level);
        self.handshake(&mut cfg).map_err(Refusal::Failed)?;
        // A query tool waits as long as the query runs; cancel is the user's.
        cfg.command_timeout(None);
        // The login's own limit bounds the handshake, with its own message. tiberius's 15 s cut
        // a paused Azure SQL database off just before it answers 40613, at 15.5 s (E1).
        cfg.handshake_timeout(None);
        cfg.authentication(self.login.method(password));
        match Client::connect(cfg, transport.compat()).await {
            Ok(client) => Ok((client, link)),
            Err(e) => {
                // `prefer` takes a plain session from a server that cannot encrypt it.
                if self.conn.tls() == TlsMode::Prefer
                    && self.level == EncryptionLevel::On
                    && matches!(&e, tiberius::error::Error::Protocol(m) if m.contains("encryption level"))
                {
                    self.level = EncryptionLevel::Off;
                    return Err(Refusal::Again);
                }
                if let (Some(i), tiberius::error::Error::Protocol(m)) = (self.instance, &e)
                    && m.contains("requested instance")
                {
                    let mut msg = format!("the server at {}:{} is not instance {i}", self.host, self.port);
                    if self.conn.port.is_some() {
                        msg.push_str(": the port belongs to another instance; leave it empty to ask the SQL Server Browser for it");
                    }
                    return Err(Refusal::Failed(DbError::new(Stage::Login, msg)));
                }
                // A server that refused the handshake may know only outdated TLS: the user is
                // asked whether to allow it, where this build can.
                // Not for a token: Azure never needs outdated TLS, and a token must not go
                // over a handshake that weak.
                if !self.legacy && self.entra.is_none() && matches!(&e, tiberius::error::Error::TlsRefused(_)) {
                    let error = tds_error(&e, Stage::Login);
                    if !crate::LEGACY_TLS {
                        return Err(Refusal::Failed(without_legacy_tls(error)));
                    }
                    let kind = PromptKind::LegacyTls {
                        connection: self.kept.map(str::to_string),
                        name: self.conn.name.clone(),
                        host: self.host.to_string(),
                        reason: error.message.clone(),
                    };
                    return Err(Refusal::Ask { kind: Box::new(kind), error });
                }
                if let tiberius::error::Error::Server(t) = &e
                    && let Some(err) = azure_error(self.conn, t.code(), t.message())
                {
                    return Err(Refusal::Failed(err));
                }
                // The server refuses a login without a password as one with a wrong one. A
                // Windows login has no password to ask for: its refusal is the answer.
                let rejected = matches!(&e, tiberius::error::Error::Server(t) if t.code() == LOGIN_FAILED);
                let mut err = tds_error(&e, Stage::Login);
                if self.legacy && err.stage == Stage::Tls {
                    err.message = format!("{} (with outdated TLS allowed)", err.message);
                }
                if rejected && let Some(entra) = &self.entra {
                    let server = if let tiberius::error::Error::Server(t) = &e { t.message() } else { "" };
                    err.message = entra_refused(self.conn, &entra.who.to_string(), server);
                    return Err(Refusal::Token(err));
                }
                if rejected && matches!(self.login, Who::Windows) {
                    err.message = windows_refused(&err.message, self.host, self.port);
                    return Err(Refusal::Failed(err));
                }
                Err(if rejected { Refusal::Password(err) } else { Refusal::Failed(err) })
            }
        }
    }

    fn tls(&self, _: &(TdsClient, Watch)) -> bool {
        self.level != EncryptionLevel::Off
    }

    fn answered(&mut self, answer: &Answer) -> bool {
        self.legacy = crate::LEGACY_TLS && matches!(answer, Answer::Allow { .. });
        self.legacy
    }

    async fn renew(&mut self) -> Result<Option<Secret>, DbError> {
        let Some(EntraLogin { who, entra }) = &mut self.entra else { return Ok(None) };
        let Some(token) = entra.renew(self.conn, self.kept).await? else { return Ok(None) };
        *who = token.signed_in();
        Ok(Some(token.secret))
    }
}

/// What the server's refusal of a token (18456) most likely means. Azure says when the token
/// has run out ("Token is expired.", checked in E1); an open session outlives its token, a new
/// login does not. Otherwise: Entra accounts are mostly contained users of one database, so
/// without a database the login went to `master`, where such an account has no login.
fn entra_refused(conn: &Connection, who: &str, server: &str) -> String {
    if server.contains("Token is expired") {
        return match conn.auth() {
            DbAuth::EntraToken => format!("the token of {who} has run out: paste a new one"),
            _ => format!("the token of {who} has run out, and so had the one the Azure CLI gave next: check the computer's clock"),
        };
    }
    match conn.database.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(db) => format!("the server refused the token of {who}: the account may have no user in database {db}"),
        None => format!("the server refused the token of {who}: the account may have no login in master; give the database it has a user in"),
    }
}

/// Ours for Azure SQL's two usual first refusals, for any login: a firewall that does not let
/// the client's address in (which behind SSH is the SSH host's), and a database that is not
/// available, which for a paused serverless database means it is waking up. No retry of our own:
/// waking takes about a minute, and the user decides when to try again. The firewall's refusal
/// runs the connection's script before connecting again (PLAN-CONNECT-SCRIPT section 4): for a
/// connection with a script, the script is what allows the address, not the portal, and the
/// connect's error says that it ran ([`crate::script::Retry::told`]).
fn azure_refused(conn: &Connection, code: u32, server: &str) -> Option<String> {
    match code {
        FIREWALL => {
            let address = quoted_after(server, "IP address").map_or_else(|| "this client's address".to_string(), |a| format!("address {a}"));
            let whose = if conn.ssh.is_some() { " (behind SSH: the SSH host's address)" } else { "" };
            Some(match &conn.before {
                Some(_) => format!("the server's firewall does not let {address} in{whose}; a new rule can take a few minutes"),
                None => format!(
                    "the server's firewall does not let {address} in{whose}: allow it in the server's networking settings (Azure portal: the SQL server, Networking); a new rule can take a few minutes"
                ),
            })
        }
        NOT_AVAILABLE => {
            let database = conn.database.as_deref().map(str::trim).filter(|d| !d.is_empty()).map_or_else(String::new, |d| format!(" {d}"));
            Some(format!("the database{database} is not available right now; a paused serverless database is waking up: try again in a minute"))
        }
        _ => None,
    }
}

/// The login error for Azure SQL's refusal `code` with the server's text `server`, when it is
/// one of ours ([`azure_refused`]). The firewall's names the address it refused for the scripts
/// before connecting, which run again for it.
fn azure_error(conn: &Connection, code: u32, server: &str) -> Option<DbError> {
    let err = DbError::new(Stage::Login, azure_refused(conn, code, server)?).with_number(i64::from(code));
    Some(match code {
        FIREWALL => err.with_blocked(Blocked::Login { seen: quoted_after(server, "IP address").map(str::to_string) }),
        _ => err,
    })
}

/// The first `'…'` after `label` in `message`.
fn quoted_after<'m>(message: &'m str, label: &str) -> Option<&'m str> {
    let rest = &message[message.find(label)? + label.len()..];
    let start = rest.find('\'')? + 1;
    let len = rest[start..].find('\'')?;
    Some(&rest[start..start + len]).filter(|a| !a.is_empty() && a.len() <= 45)
}

/// What a refused Windows login says: the server's words, and the two reasons it has. Windows
/// takes Kerberos only where the SPN `tiberius` asks a ticket for, built from the profile's host
/// as written (no DNS lookup of its full name), is registered; otherwise it logs in with NTLM,
/// which a server that takes only Kerberos refuses.
fn windows_refused(server: &str, host: &str, port: u16) -> String {
    format!(
        "{server} (Windows login: the server has no login for this Windows user, or it takes only Kerberos, which needs the SPN MSSQLSvc/{host}:{port} registered for it; a short name or an address in the profile gets no ticket)"
    )
}

/// Connects and logs in (see [`crate::login`]). For a SQL login, a password the keyring does
/// not have is asked through the prompt bridge after the server rejected the login, and a
/// rejected stored password is asked again; a Windows login asks nothing.
pub(crate) async fn connect(ctx: &ConnectCtx, conn: &Connection, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<MssqlSession, DbError> {
    let host = login::host(conn)?;
    let instance = conn.instance();
    let who = who(conn)?;
    // What the questions for a password name; the other logins are asked none.
    let user = match who {
        Who::Sql(u) => u,
        Who::Windows | Who::Entra => "",
    };
    // An Entra ID login's token goes only to a server whose certificate is checked against its
    // name: refused before the Azure CLI runs.
    kvero_core::config::connect_check(conn)?;
    // Nor to a server the user has not let it go to, and so for the Windows user's sign-in.
    crate::handover::allowed(ctx, conn).await?;
    // The login is always encrypted; `off` leaves the rest of the session plain. Only `verify`
    // checks the certificate (`TrustServerCertificate=false`), against the name in the profile.
    let tls_config = if conn.tls() == TlsMode::Verify {
        let config = tls::verifying(conn.tls_ca.as_deref())?;
        tls::server_name(&host)?;
        config
    } else {
        tls::unchecked()?
    };
    let level = match conn.tls() {
        TlsMode::Off => EncryptionLevel::Off,
        TlsMode::Prefer => EncryptionLevel::On,
        TlsMode::Require | TlsMode::Verify => EncryptionLevel::Required,
    };
    // The token comes first, before SSH and the network: a missing or signed-out Azure CLI
    // fails at once.
    let token = match who {
        Who::Entra => {
            let t = Entra::login_token(ctx, conn).await?;
            progress(Stage::Token);
            Some(t)
        }
        _ => None,
    };
    let route = route(ctx, conn).await?;
    let port = match conn.effective_port() {
        Some(Port::FromBrowser(i)) => {
            // The Browser answers over UDP, which an SSH tunnel does not carry.
            if !matches!(route, Route::Direct) {
                return Err(DbError::new(
                    Stage::Channel,
                    format!("behind SSH the SQL Server Browser cannot be asked for the port of instance {i}: give the port"),
                ));
            }
            browser::instance_port(&host, browser::BROWSER_PORT, i).await?
        }
        _ => login::port(conn)?,
    };
    // Never for a token (see `MsLogin::attempt`), whatever the profile says, nor in a build
    // without `legacy-tls`: there the profile's `tls_legacy` is kept for a build that has it, and
    // the `rustls` handshake is tried, which a server upgraded since takes.
    let legacy = crate::LEGACY_TLS && conn.tls_legacy && !matches!(who, Who::Entra);
    let entra = token.as_ref().map(|t| EntraLogin { who: t.signed_in(), entra: &ctx.entra });
    let kept = ctx.kept_id(conn);
    let mut login = MsLogin {
        conn,
        kept,
        route: &route,
        host: &host,
        port,
        instance,
        login: who,
        entra,
        tls_config,
        level,
        legacy,
        #[cfg(feature = "legacy-tls")]
        connector: None,
    };
    let (client, link) = match token {
        Some(t) => login::log_in_with_token(ctx, conn, t.secret, &mut login, &mut *progress).await?,
        None => login::log_in(ctx, conn, user, &mut login, &mut *progress).await?.0,
    };
    let tls = login.level != EncryptionLevel::Off;
    let mut s = MssqlSession::start(client, link, conn.auth(), tls, login.legacy);
    // The token that logged in, which a renewal after a refusal may have replaced.
    s.signed_in = login.entra.map(|e| e.who);
    s.load_info().await;
    progress(Stage::Login);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::{Engine, ErrorCode};

    /// A SQL login needs its user; a Windows login needs none and keeps no password, and is
    /// made only on Windows, which a profile elsewhere is told at the login.
    #[test]
    fn who_logs_in() {
        let mut c = Connection::new(Engine::Mssql);
        let missing = who(&c).err().unwrap();
        assert_eq!(missing.stage, Stage::Login);
        assert!(missing.message.contains("no user given"), "{}", missing.message);
        c.user = Some("report".into());
        assert!(matches!(who(&c), Ok(Who::Sql("report"))));
        assert!(c.uses_password());

        c.auth = DbAuth::Windows;
        assert!(!c.uses_password());
        if sspi::AVAILABLE {
            assert!(matches!(who(&c).map(|w| w.method(None)), Ok(AuthMethod::Sspi(_))));
        } else {
            let e = who(&c).err().unwrap();
            assert_eq!(e.stage, Stage::Login);
            assert!(e.message.contains("only where Kvero runs on Windows"), "{}", e.message);
        }
        // Another engine's profile that names it logs in with its own login.
        c.engine = Engine::Postgres;
        assert!(c.uses_password());
    }

    /// Azure's firewall refusal names the address (behind SSH, the SSH host's, which ours says);
    /// a database that is not available is said to be waking up. Other numbers are not ours.
    #[test]
    fn azure_refusals_say_what_to_do() {
        let firewall = "Cannot open server 'kvero' requested by the login. Client with IP address '203.0.113.7' is not allowed to access the server.  To enable access, use the Azure Management Portal or run sp_set_firewall_rule on the master database to create a firewall rule for this IP address or address range.  It may take up to five minutes for this change to take effect.";
        let mut c = Connection::new(Engine::Mssql);
        assert_eq!(
            azure_refused(&c, FIREWALL, firewall).as_deref(),
            Some(
                "the server's firewall does not let address 203.0.113.7 in: allow it in the server's networking settings (Azure portal: the SQL server, Networking); a new rule can take a few minutes"
            )
        );
        c.ssh = Some("jump".into());
        let behind = azure_refused(&c, FIREWALL, "no address here").unwrap();
        assert!(behind.starts_with("the server's firewall does not let this client's address in (behind SSH: the SSH host's address): "), "{behind}");
        c.database = Some("erp".into());
        assert_eq!(
            azure_refused(&c, NOT_AVAILABLE, "Database 'erp' on server 'kvero' is not currently available.").as_deref(),
            Some("the database erp is not available right now; a paused serverless database is waking up: try again in a minute")
        );
        assert_eq!(azure_refused(&c, LOGIN_FAILED, firewall), None);
    }

    /// PLAN-CONNECT-SCRIPT section 4: the firewall's refusal runs the connection's script again,
    /// which is told the address the server saw; for a connection with a script, the error does
    /// not send the user to the portal, as the script is what allows the address. A database
    /// that is not available is no firewall's doing.
    #[test]
    fn the_firewall_refusal_runs_the_script_again() {
        let firewall = "Cannot open server 'kvero' requested by the login. Client with IP address '203.0.113.7' is not allowed to access the server.";
        let mut c = Connection::new(Engine::Mssql);
        let e = azure_error(&c, FIREWALL, firewall).unwrap();
        assert_eq!((e.stage, e.code), (Stage::Login, Some(ErrorCode::Number(40615))));
        assert_eq!(e.blocked.as_deref(), Some(&Blocked::Login { seen: Some("203.0.113.7".into()) }));
        assert_eq!(azure_error(&c, FIREWALL, "no address here").unwrap().blocked.as_deref(), Some(&Blocked::Login { seen: None }));
        c.before = Some("acme-fw".into());
        assert_eq!(
            azure_error(&c, FIREWALL, firewall).unwrap().message,
            "the server's firewall does not let address 203.0.113.7 in; a new rule can take a few minutes"
        );
        assert_eq!(azure_error(&c, NOT_AVAILABLE, "Database 'erp' on server 'kvero' is not currently available.").unwrap().blocked, None);
    }

    /// A refused token: run out (Azure says so), else no user in the database, or none given.
    #[test]
    fn a_refused_token_says_why() {
        let expired = "Login failed for user '<token-identified principal>'. Token is expired.";
        let other = "Login failed for user '<token-identified principal>'.";
        let mut c = Connection::new(Engine::Mssql);
        c.auth = DbAuth::EntraToken;
        assert_eq!(entra_refused(&c, "ann", expired), "the token of ann has run out: paste a new one");
        c.auth = DbAuth::EntraCli;
        assert!(entra_refused(&c, "ann", expired).ends_with("check the computer's clock"));
        assert!(entra_refused(&c, "ann", other).ends_with("give the database it has a user in"));
        c.database = Some("erp".into());
        assert_eq!(entra_refused(&c, "ann", other), "the server refused the token of ann: the account may have no user in database erp");
    }
}

/// The Windows login's rounds, against a server played from a script over an in-memory stream:
/// what the login sends, what each token of the server's is answered with, and how a refusal
/// and a failing context end it. The security context is a stand-in, so this runs everywhere;
/// SSPI itself is `kvero_platform::sspi`'s.
#[cfg(test)]
mod windows_login {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use tiberius::{AuthMethod, Client, Config, EncryptionLevel, SspiContext, SspiFuture, SspiStep};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio_util::compat::TokioAsyncReadCompatExt;

    use super::tds_error;
    use kvero_core::driver::Stage;

    const PRELOGIN: u8 = 0x12;
    const LOGIN7: u8 = 0x10;
    const SSPI: u8 = 0x11;
    const REPLY: u8 = 0x04;

    /// What a context was given, call by call (`None` for the first).
    type Seen = Arc<Mutex<Vec<Option<Vec<u8>>>>>;

    /// A context that gives its steps in turn and keeps what it was given.
    struct Scripted {
        steps: VecDeque<SspiStep>,
        seen: Seen,
    }

    impl SspiContext for Scripted {
        fn step(&mut self, input: Option<Vec<u8>>) -> SspiFuture<'_> {
            self.seen.lock().unwrap().push(input);
            let step = self.steps.pop_front().expect("a step more than the script has");
            Box::pin(async move { Ok(step) })
        }
    }

    /// A step that is done with the server.
    fn done(token: &[u8]) -> SspiStep {
        SspiStep { token: token.to_vec(), awaits_proof: false }
    }

    /// A step after which the context waits for the server's proof of who it is.
    fn awaiting(token: &[u8]) -> SspiStep {
        SspiStep { token: token.to_vec(), awaits_proof: true }
    }

    /// A login through `Scripted` with these steps, and what it is given; the SPN it is made
    /// for is checked.
    fn login(steps: &[SspiStep]) -> (Config, Seen) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (tokens, kept) = (steps.iter().cloned().collect::<VecDeque<_>>(), seen.clone());
        let mut config = Config::new();
        config.host("db.example");
        config.port(1433);
        config.encryption(EncryptionLevel::NotSupported);
        config.authentication(AuthMethod::sspi(move |spn| {
            assert_eq!(spn, "MSSQLSvc/db.example:1433");
            Ok(Box::new(Scripted { steps: tokens.clone(), seen: kept.clone() }) as Box<dyn SspiContext>)
        }));
        (config, seen)
    }

    async fn send(s: &mut DuplexStream, ty: u8, payload: &[u8]) {
        let mut packet = vec![ty, 0x01];
        packet.extend_from_slice(&(8 + payload.len() as u16).to_be_bytes());
        packet.extend_from_slice(&[0, 0, 1, 0]);
        packet.extend_from_slice(payload);
        s.write_all(&packet).await.unwrap();
    }

    /// The next message's type and payload, from as many packets as it takes; `None` once the
    /// client has gone.
    async fn receive(s: &mut DuplexStream) -> Option<(u8, Vec<u8>)> {
        let mut message = Vec::new();
        loop {
            let mut header = [0u8; 8];
            s.read_exact(&mut header).await.ok()?;
            let at = message.len();
            message.resize(at + usize::from(u16::from_be_bytes([header[2], header[3]])) - 8, 0);
            s.read_exact(&mut message[at..]).await.unwrap();
            if header[1] & 0x01 != 0 {
                return Some((header[0], message));
            }
        }
    }

    /// Answers the prelogin, with no encryption, and returns the LOGIN7's SSPI data, checking
    /// that the login asks for integrated security.
    async fn prelogin_and_login(s: &mut DuplexStream) -> Vec<u8> {
        assert_eq!(receive(s).await.unwrap().0, PRELOGIN);
        // ENCRYPTION at offset 6, one byte: not supported; then the terminator.
        send(s, REPLY, &[0x01, 0x00, 0x06, 0x00, 0x01, 0xFF, 0x02]).await;
        let (ty, login) = receive(s).await.unwrap();
        assert_eq!(ty, LOGIN7);
        assert_ne!(login[25] & 0x80, 0, "fIntSecurity");
        let at = usize::from(u16::from_le_bytes([login[78], login[79]]));
        let short = u16::from_le_bytes([login[80], login[81]]);
        let long = u32::from_le_bytes([login[90], login[91], login[92], login[93]]);
        // cbSSPILong holds the length of a token that does not fit cbSSPI, and only then.
        let len = if short == 0xFFFF { long as usize } else { usize::from(short) };
        assert!(short == 0xFFFF || long == 0, "cbSSPILong {long} beside cbSSPI {short}");
        login[at..at + len].to_vec()
    }

    fn sspi_token(bytes: &[u8]) -> Vec<u8> {
        let mut t = vec![0xED];
        t.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        t.extend_from_slice(bytes);
        t
    }

    fn login_ack_and_done() -> Vec<u8> {
        let mut body = vec![1];
        body.extend_from_slice(&0x7400_0004u32.to_be_bytes());
        body.push(3);
        for unit in "SQL".encode_utf16() {
            body.extend_from_slice(&unit.to_le_bytes());
        }
        body.extend_from_slice(&[16, 0, 0, 0]);
        let mut t = vec![0xAD];
        t.extend_from_slice(&(body.len() as u16).to_le_bytes());
        t.extend_from_slice(&body);
        t.extend_from_slice(&[0xFD, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        t
    }

    fn login_failed() -> Vec<u8> {
        let mut body = 18456u32.to_le_bytes().to_vec();
        body.extend_from_slice(&[1, 14]);
        let message = "Login failed for user 'DOMAIN\\ann'.";
        body.extend_from_slice(&(message.encode_utf16().count() as u16).to_le_bytes());
        for unit in message.encode_utf16() {
            body.extend_from_slice(&unit.to_le_bytes());
        }
        body.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut t = vec![0xAA];
        t.extend_from_slice(&(body.len() as u16).to_le_bytes());
        t.extend_from_slice(&body);
        t.extend_from_slice(&[0xFD, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        t
    }

    /// NTLM's rounds: the first token with the login, the answer to the server's challenge in
    /// an SSPI message, then the server's acknowledgement.
    #[tokio::test(flavor = "current_thread")]
    async fn answers_the_challenge_in_an_sspi_message() {
        let (config, seen) = login(&[done(b"negotiate"), done(b"authenticate")]);
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let script = tokio::spawn(async move {
            assert_eq!(prelogin_and_login(&mut server).await, b"negotiate");
            send(&mut server, REPLY, &sspi_token(b"challenge")).await;
            assert_eq!(receive(&mut server).await, Some((SSPI, b"authenticate".to_vec())));
            send(&mut server, REPLY, &login_ack_and_done()).await;
            assert_eq!(receive(&mut server).await, None, "nothing more after the acknowledgement");
        });
        drop(Client::connect(config, client.compat()).await.unwrap());
        script.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [None, Some(b"challenge".to_vec())]);
    }

    /// Kerberos with mutual authentication: the server's one token, its proof, comes with its
    /// acknowledgement, and a complete context sends nothing more.
    #[tokio::test(flavor = "current_thread")]
    async fn a_last_token_with_the_acknowledgement_needs_no_answer() {
        let (config, seen) = login(&[awaiting(b"ap-req"), done(b"")]);
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let script = tokio::spawn(async move {
            assert_eq!(prelogin_and_login(&mut server).await, b"ap-req");
            let mut reply = sspi_token(b"ap-rep");
            reply.extend_from_slice(&login_ack_and_done());
            send(&mut server, REPLY, &reply).await;
            assert_eq!(receive(&mut server).await, None, "no SSPI message after a complete context");
        });
        drop(Client::connect(config, client.compat()).await.unwrap());
        script.await.unwrap();
        assert_eq!(*seen.lock().unwrap(), [None, Some(b"ap-rep".to_vec())]);
    }

    /// A server that refuses the login says so with its error, which the login reports.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refusal_is_the_servers_error() {
        let (config, seen) = login(&[awaiting(b"ap-req")]);
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let script = tokio::spawn(async move {
            prelogin_and_login(&mut server).await;
            send(&mut server, REPLY, &login_failed()).await;
        });
        let e = Client::connect(config, client.compat()).await.err().unwrap();
        script.await.unwrap();
        assert!(matches!(&e, tiberius::error::Error::Server(t) if t.code() == 18456), "{e}");
        assert_eq!(*seen.lock().unwrap(), [None]);
    }

    /// A server that acknowledges a Kerberos login without its proof of who it is is not the
    /// one the ticket was for: the login is refused on this side, in plain words.
    #[tokio::test(flavor = "current_thread")]
    async fn an_acknowledgement_without_the_servers_proof_is_refused() {
        let (config, seen) = login(&[awaiting(b"ap-req")]);
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let script = tokio::spawn(async move {
            prelogin_and_login(&mut server).await;
            send(&mut server, REPLY, &login_ack_and_done()).await;
        });
        let e = Client::connect(config, client.compat()).await.err().unwrap();
        script.await.unwrap();
        let err = tds_error(&e, Stage::Login);
        assert_eq!(err.stage, Stage::Login);
        assert!(err.message.contains("without proving who it is"), "{}", err.message);
        assert_eq!(*seen.lock().unwrap(), [None]);
    }

    /// A Kerberos ticket with a large PAC (a user in many groups) does not fit cbSSPI: its length
    /// goes in cbSSPILong, and the token arrives whole over several packets.
    #[tokio::test(flavor = "current_thread")]
    async fn a_token_over_64_kb_has_its_length_in_cbsspilong() {
        let big: Vec<u8> = (0..70_000u32).map(|i| i as u8).collect();
        let (config, _) = login(&[done(&big)]);
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let expected = big.clone();
        let script = tokio::spawn(async move {
            assert_eq!(prelogin_and_login(&mut server).await, expected);
            send(&mut server, REPLY, &login_ack_and_done()).await;
        });
        drop(Client::connect(config, client.compat()).await.unwrap());
        script.await.unwrap();
    }

    /// A connection string cannot name the security context, so integrated security there is
    /// refused rather than taken as a SQL login with no user.
    #[test]
    fn integrated_security_in_a_connection_string_is_refused() {
        let e = Config::from_ado_string("Server=tcp:db.example,1433;Integrated Security=SSPI").err().unwrap();
        assert!(e.to_string().contains("AuthMethod::sspi"), "{e}");
    }

    /// A refused Windows login names the SPN Kerberos needs, built from the profile's host.
    #[test]
    fn a_refusal_names_the_spn() {
        let m = super::windows_refused("Login failed for user 'DOMAIN\\ann'.", "sql01", 1433);
        assert!(m.starts_with("Login failed for user 'DOMAIN\\ann'. (Windows login: the server has no login"), "{m}");
        assert!(m.contains("MSSQLSvc/sql01:1433"), "{m}");
    }

    /// A context that cannot be made (no credentials, no SSPI) fails the login on this side,
    /// before the login message, in Windows' words.
    #[tokio::test(flavor = "current_thread")]
    async fn a_failing_context_fails_the_login() {
        let mut config = Config::new();
        config.encryption(EncryptionLevel::NotSupported);
        config.authentication(AuthMethod::sspi(|_| Err(std::io::Error::other("Windows has no credentials of the signed-in user"))));
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let script = tokio::spawn(async move {
            assert_eq!(receive(&mut server).await.unwrap().0, PRELOGIN);
            send(&mut server, REPLY, &[0x01, 0x00, 0x06, 0x00, 0x01, 0xFF, 0x02]).await;
            assert_eq!(receive(&mut server).await, None, "no login message");
        });
        let e = Client::connect(config, client.compat()).await.err().unwrap();
        script.await.unwrap();
        let err = tds_error(&e, Stage::Login);
        assert_eq!(err.stage, Stage::Login);
        assert_eq!(err.message, "Windows has no credentials of the signed-in user");
    }
}
