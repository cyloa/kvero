//! The database login of the network drivers: the host it needs, which password goes first, how
//! long the server may take, the stages reported to a connection test, and when the user is asked
//! for a password.
//!
//! A driver says what one attempt is ([`Login`]): open the way to the server, build its client's
//! configuration, connect, and tell a refused password and a failed TLS handshake from other
//! failures. [`log_in`] does the rest, the same for every server: the password a connection test
//! was given or the one stored for the connection first; a refused login asks the user, three
//! times at most; a password that was sent and refused is forgotten for the session, and its
//! question says that it was not accepted; a failed attempt fails at the login unless at TLS
//! ([`at_login`]). A password answered is kept under the connection's id (with "Remember" also in
//! the keyring), except for a connection test's, which has none: by the prompt bridge, as the
//! answer arrives, so that it keeps its place among the changes of the kept secrets
//! ([`crate::secret_queue`]).
//!
//! A stored password goes only to the server it was given for ([`kvero_core::targets`]). Where
//! the connection goes elsewhere since, the login goes as if none was stored, and the question
//! says where the stored one was given for; an MCP tab's connect, which asks nothing about that,
//! is refused there.

use std::sync::Arc;
use std::time::Duration;

use kvero_core::config::{Connection, Port};
use kvero_core::driver::{DbError, Stage};
use kvero_core::secrets::{Lookup, Secret, SecretKey, SecretOp, Secrets};
use kvero_core::targets::{Credential, Follow, Place, Target};

use crate::prompt::{Answer, PromptHub, PromptKind};
use crate::session::{ConnectCtx, given_elsewhere, lookup_secret};

/// How long the login may take once the way to the server is open. The way itself is not timed
/// here: an SSH login may wait for the user's answers.
pub(crate) const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the user is asked for a password before the login gives up.
const QUESTIONS: usize = 3;

/// What a message calls the password stored for a connection.
const STORED: &str = "saved password";

/// How one attempt failed.
pub(crate) enum Refusal {
    /// The server refused the login for want of the right password: none was sent, or the one
    /// sent is wrong. The user is asked for one.
    Password(DbError),
    /// The driver changed how it connects (`prefer`, and a server without TLS): the next attempt
    /// goes at once, with the same password.
    Again,
    /// The driver may go on another way only with the user's leave (SQL Server's outdated TLS):
    /// `kind` is asked, outside the login's time limit, and the answer goes to
    /// [`Login::answered`]. The login ends with `error` when the user declines. Boxed, as a
    /// question is large and rare.
    Ask { kind: Box<PromptKind>, error: DbError },
    /// The server refused a token (an Entra ID login): the next attempt goes with a fresh one
    /// from [`Login::renew`], once; a token equal to the refused one is not sent again.
    Token(DbError),
    /// Anything else ends the login.
    Failed(DbError),
}

/// A driver's side of the login: what one attempt is.
pub(crate) trait Login {
    /// The way to the server an attempt goes along: a stream, MySQL's loopback port.
    type Way;
    /// What a login that worked gives the driver.
    type Client;
    /// Opens the way, reporting each stage that passed (SSH, the channel or TCP). Its errors
    /// keep the stage the driver gives them.
    async fn open(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<Self::Way, DbError>;
    /// Logs in along `way` with `password` (none: the login goes without one). An error that
    /// ends the attempt fails at [`Stage::Tls`] where the driver found the TLS handshake failed,
    /// and at [`Stage::Login`] whatever other stage the driver gave it ([`at_login`]).
    async fn attempt(&mut self, way: Self::Way, password: Option<&Secret>) -> Result<Self::Client, Refusal>;
    /// Whether the login that gave `client` went over TLS.
    fn tls(&self, client: &Self::Client) -> bool;
    /// Takes the user's answer to a [`Refusal::Ask`]: whether the next attempt goes ahead.
    fn answered(&mut self, _answer: &Answer) -> bool {
        false
    }
    /// After a [`Refusal::Token`]: a fresh token to try instead, if the driver can get one.
    /// Runs between two attempts, outside the login's time limit, as getting a token has a
    /// limit of its own.
    async fn renew(&mut self) -> Result<Option<Secret>, DbError> {
        Ok(None)
    }
}

/// The error of an attempt that failed, at the stage it failed at: [`Stage::Login`], unless the
/// driver found that the TLS handshake failed.
///
/// The way to the server is open by then, and it reported its own stages (SSH, the channel or
/// TCP); no session is up yet. So whatever ends the attempt ends the login, also when a driver
/// read it as a connection that dropped or a message it did not expect: the server refused the
/// login, closed the connection in the middle of it, or is not the server the profile says. Seen
/// as "connection lost", it would point at a session that never was, and a connection test
/// would show it in place of the login's step. TLS is kept apart because it points elsewhere: at
/// the profile's TLS mode or certificate, not at the user, the password or the database.
pub(crate) fn at_login(mut e: DbError) -> DbError {
    if e.stage != Stage::Tls {
        e.stage = Stage::Login;
    }
    e
}

/// The database host of `conn`, which every network server needs.
pub(crate) fn host(conn: &Connection) -> Result<String, DbError> {
    conn.host.clone().filter(|h| !h.trim().is_empty()).ok_or_else(|| DbError::new(Stage::Tcp, "no database host given"))
}

/// The database port of `conn`: its own, or its engine's default ([`Connection::effective_port`]).
/// Only a SQL Server instance named without a port has none yet, which its driver asks the SQL
/// Server Browser for.
pub(crate) fn port(conn: &Connection) -> Result<u16, DbError> {
    conn.effective_port().and_then(Port::known).ok_or_else(|| DbError::new(Stage::Tcp, "no database port given"))
}

/// Where the questions for a password go: the prompt bridge, or a test's answers.
pub(crate) trait Ask {
    async fn ask(&self, kind: PromptKind) -> Answer;
}

impl Ask for PromptHub {
    async fn ask(&self, kind: PromptKind) -> Answer {
        PromptHub::ask(self, kind).await
    }
}

/// What a login starts with.
#[derive(Default)]
struct First {
    password: Option<Secret>,
    /// The password is the one stored for the connection.
    stored: bool,
    /// Where the login goes, and that the stored password was given for another place.
    place: Place,
    /// The user is not asked for a password in place of a stored one given for another place
    /// ([`ConnectFor::asks_moved`](crate::session::ConnectFor::asks_moved)).
    refuses_moved: bool,
}

/// The database password `conn` logs in with first: the one a connection test was given, else
/// the one stored for the connection, if it was given for where the connection goes. One whose
/// login takes none (SQL Server's Windows login) does not look in the keyring.
async fn first_password(ctx: &ConnectCtx, conn: &Connection) -> First {
    let target = Target::of(conn, &ctx.ssh_profiles);
    let mut first = First { refuses_moved: !ctx.purpose.asks_moved(), ..First::default() };
    if let Some(p) = ctx.purpose.password().filter(|_| conn.uses_password()) {
        first.password = Some(p.clone());
    } else if let Some(id) = ctx.kept_id(conn).filter(|_| conn.uses_password()) {
        // What is kept for the saved connection goes with a test of the form opened from it.
        let given = ctx.saved_target.as_ref().map_or_else(|| target.clone(), |(_, saved)| saved.clone());
        match lookup_secret(&ctx.secrets, SecretKey::database(id), given).await {
            Lookup::Fits(p) => (first.password, first.stored) = (Some(p), true),
            Lookup::Moved(m) => first.place.moved = Some(m),
            Lookup::Nothing => {}
        }
    }
    first.place.target = target;
    first
}

/// Logs `user` in to `conn` through `login`, calling `progress` once with each stage that passed,
/// however many attempts the login takes, TLS last where the login went over it. The client, and
/// the password it logged in with.
pub(crate) async fn log_in<L: Login>(
    ctx: &ConnectCtx,
    conn: &Connection,
    user: &str,
    login: &mut L,
    progress: &mut (dyn FnMut(Stage) + Send),
) -> Result<(L::Client, Option<Secret>), DbError> {
    let first = first_password(ctx, conn).await;
    let (stored, target) = (first.stored && ctx.saved_target.is_none(), first.place.target.clone());
    let done = attempts(&ctx.secrets, &*ctx.prompts, conn, ctx.kept_id(conn), user, first, login, progress).await?;
    if let Some(id) = ctx.kept_id(conn).filter(|_| stored) {
        // The stored password went over TLS stricter than it was given for: from now on it is
        // for that, and a mode as weak as before is asked about.
        let now = Follow { credential: Credential::Secret(SecretKey::database(id)), from: Some(target.clone()), to: target };
        let secrets = ctx.secrets.clone();
        let _ = tokio::task::spawn_blocking(move || SecretOp::Follow(vec![now]).hold(&secrets)).await;
    }
    Ok(done)
}

/// [`log_in`] with a token (an Entra ID login) where the password goes: the server never asks
/// for one, and a refused token is renewed once ([`Refusal::Token`]).
pub(crate) async fn log_in_with_token<L: Login>(
    ctx: &ConnectCtx,
    conn: &Connection,
    token: Secret,
    login: &mut L,
    progress: &mut (dyn FnMut(Stage) + Send),
) -> Result<L::Client, DbError> {
    let first = First { password: Some(token), ..First::default() };
    attempts(&ctx.secrets, &*ctx.prompts, conn, ctx.kept_id(conn), "", first, login, progress).await.map(|(client, _)| client)
}

/// [`log_in`] with what it starts with and where its questions go. What the user
/// answers is kept under connection id `kept`, and a refused password is forgotten there; with
/// none, nothing is kept.
#[allow(clippy::too_many_arguments)]
async fn attempts<L: Login, A: Ask>(
    secrets: &Arc<Secrets>,
    prompts: &A,
    conn: &Connection,
    kept: Option<&str>,
    user: &str,
    first: First,
    login: &mut L,
    progress: &mut (dyn FnMut(Stage) + Send),
) -> Result<(L::Client, Option<Secret>), DbError> {
    let key = kept.map(SecretKey::database);
    let First { mut password, place, refuses_moved, .. } = first;
    let mut asked = 0;
    let mut renewed = false;
    // A retry goes through the stages again; each is reported once.
    let mut reported: Vec<Stage> = Vec::new();
    let mut progress = move |s: Stage| {
        if !reported.contains(&s) {
            reported.push(s);
            progress(s);
        }
    };
    loop {
        let way = login.open(&mut progress).await?;
        let refused = match tokio::time::timeout(LOGIN_TIMEOUT, login.attempt(way, password.as_ref())).await {
            Err(_) => {
                let secs = LOGIN_TIMEOUT.as_secs();
                return Err(DbError::new(Stage::Login, format!("the server did not finish the login within {secs} s")));
            }
            Ok(Ok(client)) => {
                if login.tls(&client) {
                    progress(Stage::Tls);
                }
                return Ok((client, password));
            }
            Ok(Err(Refusal::Again)) => continue,
            Ok(Err(Refusal::Ask { kind, error })) => {
                if login.answered(&prompts.ask(*kind).await) {
                    continue;
                }
                return Err(at_login(error));
            }
            Ok(Err(Refusal::Failed(e))) => return Err(at_login(e)),
            Ok(Err(Refusal::Token(e))) => {
                if renewed {
                    return Err(at_login(e));
                }
                renewed = true;
                // The server's refusal is what the login ends with; a fresh token that could
                // not be got only adds why there was no second try.
                match login.renew().await {
                    Ok(Some(fresh)) if Some(&fresh) != password.as_ref() => {
                        password = Some(fresh);
                        continue;
                    }
                    Ok(_) => return Err(at_login(e)),
                    Err(r) => {
                        let mut e = at_login(e);
                        e.message = format!("{}; a fresh token could not be got: {}", e.message, r.message);
                        return Err(e);
                    }
                }
            }
            Ok(Err(Refusal::Password(e))) => at_login(e),
        };
        if asked >= QUESTIONS {
            return Err(refused);
        }
        if refuses_moved && place.moved.is_some() {
            return Err(given_elsewhere(Stage::Login, &place, STORED));
        }
        // "The password was not accepted" is what the question then says: only when one was
        // sent. A server refuses a login without one too (MySQL, SQL Server), and the user was
        // not wrong then.
        let retry = password.is_some();
        if retry && let Some(key) = &key {
            secrets.forget_session(key);
        }
        // The question names the connection the answer is kept under (none for a connection
        // test with a typed password), and the prompt bridge keeps it as it arrives.
        let kind = PromptKind::DatabasePassword {
            connection: kept.map(str::to_string),
            name: conn.name.clone(),
            user: user.to_string(),
            retry,
            place: Box::new(place.clone()),
        };
        match prompts.ask(kind).await {
            Answer::Secret { secret, .. } => {
                password = Some(secret);
                asked += 1;
            }
            // Cancelled after the server refused a password: its refusal says what went wrong,
            // as "no password was given" would not.
            _ if retry => return Err(refused),
            _ => return Err(DbError::new(Stage::Login, "no password was given")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use kvero_core::driver::Engine;

    use super::*;

    /// A server that lets in `right`, refuses every other password and none, and at first does
    /// not speak TLS `again` times.
    struct Server {
        right: &'static str,
        again: usize,
        /// The passwords the attempts sent.
        sent: Vec<Option<String>>,
        /// Any other failure, for every attempt.
        broken: bool,
        /// Refuses the handshake until the user allowed another one.
        asks: bool,
    }

    impl Login for Server {
        type Way = ();
        type Client = &'static str;

        async fn open(&mut self, progress: &mut (dyn FnMut(Stage) + Send)) -> Result<(), DbError> {
            progress(Stage::SshAuth);
            progress(Stage::Channel);
            Ok(())
        }

        async fn attempt(&mut self, _: (), password: Option<&Secret>) -> Result<&'static str, Refusal> {
            self.sent.push(password.map(|p| p.expose().to_string()));
            if self.again > 0 {
                self.again -= 1;
                return Err(Refusal::Again);
            }
            if self.broken {
                return Err(Refusal::Failed(DbError::new(Stage::Tls, "no TLS")));
            }
            if self.asks {
                let kind = PromptKind::LegacyTls { connection: Some("c".into()), name: "Shop".into(), host: "h".into(), reason: "refused".into() };
                return Err(Refusal::Ask { kind: Box::new(kind), error: DbError::new(Stage::Tls, "refused") });
            }
            match password {
                Some(p) if p.expose() == self.right => Ok("client"),
                _ => Err(Refusal::Password(DbError::new(Stage::Login, "login failed"))),
            }
        }

        fn tls(&self, _: &&'static str) -> bool {
            true
        }

        fn answered(&mut self, answer: &Answer) -> bool {
            self.asks = !matches!(answer, Answer::Allow { .. });
            !self.asks
        }
    }

    /// Answers each question with the next of `answers` (none left: the dialog is closed), and
    /// keeps the questions as `retry` flags, and the connections the password questions name
    /// (which the prompt bridge keeps the answer under).
    struct User {
        answers: RefCell<Vec<&'static str>>,
        asked: RefCell<Vec<bool>>,
        named: RefCell<Vec<Option<String>>>,
    }

    impl User {
        fn new(answers: &[&'static str]) -> User {
            let answers = RefCell::new(answers.iter().rev().copied().collect());
            User { answers, asked: RefCell::new(Vec::new()), named: RefCell::new(Vec::new()) }
        }
    }

    impl Ask for User {
        async fn ask(&self, kind: PromptKind) -> Answer {
            let retry = match kind {
                PromptKind::DatabasePassword { retry, connection, .. } => {
                    self.named.borrow_mut().push(connection);
                    retry
                }
                // "allow" allows it; anything else declines.
                PromptKind::LegacyTls { .. } => {
                    self.asked.borrow_mut().push(false);
                    return match self.answers.borrow_mut().pop() {
                        Some("allow") => Answer::Allow { remember: false },
                        _ => Answer::Cancel,
                    };
                }
                kind => panic!("not a password question: {kind:?}"),
            };
            self.asked.borrow_mut().push(retry);
            match self.answers.borrow_mut().pop() {
                Some(a) => Answer::Secret { secret: Secret::new(a), remember: false },
                None => Answer::Cancel,
            }
        }
    }

    fn conn(id: &str) -> Connection {
        let mut c = Connection::new(Engine::Postgres);
        c.id = id.into();
        c.name = "Shop".into();
        c
    }

    /// What differs between the passwords the attempts sent and `want` (`None`: no password),
    /// told without the passwords: the attempts by number, or how many there were.
    fn sent_unlike(sent: &[Option<String>], want: &[Option<&str>]) -> Vec<String> {
        if sent.len() != want.len() {
            return vec![format!("{} attempts, not {}", sent.len(), want.len())];
        }
        let unlike = sent.iter().zip(want).enumerate().filter(|(_, (s, w))| s.as_deref() != **w);
        unlike.map(|(i, _)| format!("attempt {} sent another password, or none", i + 1)).collect()
    }

    async fn run(
        server: &mut Server,
        user: &User,
        secrets: &Arc<Secrets>,
        first: Option<&str>,
        id: &str,
    ) -> (Result<(&'static str, Option<Secret>), DbError>, Vec<Stage>) {
        let mut stages = Vec::new();
        let kept = (!id.is_empty()).then_some(id);
        let first = First { password: first.map(Secret::new), ..First::default() };
        let r = attempts(secrets, user, &conn(id), kept, "u", first, server, &mut |s| stages.push(s)).await;
        (r, stages)
    }

    /// A server that takes only the token `right`, refusing others as an Entra login refuses a
    /// token (18456); its renew hands out `fresh` in turn.
    struct TokenServer {
        right: &'static str,
        fresh: Vec<&'static str>,
        sent: Vec<String>,
        renewed: usize,
    }

    impl Login for TokenServer {
        type Way = ();
        type Client = &'static str;

        async fn open(&mut self, _: &mut (dyn FnMut(Stage) + Send)) -> Result<(), DbError> {
            Ok(())
        }

        async fn attempt(&mut self, _: (), token: Option<&Secret>) -> Result<&'static str, Refusal> {
            let token = token.expect("a token is always sent").expose().to_string();
            let ok = token == self.right;
            self.sent.push(token);
            if ok { Ok("client") } else { Err(Refusal::Token(DbError::new(Stage::Login, "token refused"))) }
        }

        fn tls(&self, _: &&'static str) -> bool {
            true
        }

        async fn renew(&mut self) -> Result<Option<Secret>, DbError> {
            self.renewed += 1;
            // "fail" stands for an Azure CLI that cannot give a fresh token.
            if self.fresh.first() == Some(&"fail") {
                return Err(DbError::new(Stage::Token, "the Azure CLI is not signed in"));
            }
            Ok((!self.fresh.is_empty()).then(|| Secret::new(self.fresh.remove(0))))
        }
    }

    async fn run_token(server: &mut TokenServer, first: &str) -> Result<&'static str, DbError> {
        let secrets = Arc::new(Secrets::session_only("tests"));
        // No answers: a password question would be cancelled, and the test sees it asked.
        let user = User::new(&[]);
        let first = First { password: Some(Secret::new(first)), ..First::default() };
        let r = attempts(&secrets, &user, &conn("c"), Some("c"), "", first, server, &mut |_| {}).await;
        assert!(user.asked.borrow().is_empty(), "a token login never asks for a password");
        r.map(|(client, _)| client)
    }

    /// A refused token is renewed once: a fresh one logs in; the same one again is not sent a
    /// second time; a second refusal ends the login.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_token_is_renewed_once() {
        let mut server = TokenServer { right: "new", fresh: vec!["new"], sent: Vec::new(), renewed: 0 };
        assert_eq!(run_token(&mut server, "old").await.unwrap(), "client");
        assert_eq!((server.sent.as_slice(), server.renewed), (&["old".to_string(), "new".to_string()][..], 1));

        let mut server = TokenServer { right: "new", fresh: vec!["old"], sent: Vec::new(), renewed: 0 };
        let e = run_token(&mut server, "old").await.err().unwrap();
        assert_eq!((e.stage, e.message.as_str(), server.sent.len()), (Stage::Login, "token refused", 1), "the same token is not sent again");

        let mut server = TokenServer { right: "never", fresh: vec!["newer", "newest"], sent: Vec::new(), renewed: 0 };
        let e = run_token(&mut server, "old").await.err().unwrap();
        assert_eq!((e.stage, server.sent.len(), server.renewed), (Stage::Login, 2, 1), "renewed once only");

        let mut server = TokenServer { right: "new", fresh: Vec::new(), sent: Vec::new(), renewed: 0 };
        assert!(run_token(&mut server, "old").await.is_err(), "no fresh token: the refusal stands");

        let mut server = TokenServer { right: "new", fresh: vec!["fail"], sent: Vec::new(), renewed: 0 };
        let e = run_token(&mut server, "old").await.err().unwrap();
        assert_eq!(
            (e.stage, e.message.as_str()),
            (Stage::Login, "token refused; a fresh token could not be got: the Azure CLI is not signed in"),
            "the refusal stays the error, at the login"
        );
    }

    /// A login without a password that the server refuses asks without saying that a password
    /// was refused; a wrong one sent asks again and says so. The questions name the connection
    /// their answers are kept under, and each stage is reported once over all attempts.
    #[tokio::test(flavor = "current_thread")]
    async fn the_question_says_not_accepted_only_for_a_password_sent() {
        let secrets = Arc::new(Secrets::session_only("tests"));
        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&["typo", "pw"]);
        let (r, stages) = run(&mut server, &user, &secrets, None, "c").await;
        let (client, password) = r.unwrap();
        assert_eq!(client, "client");
        assert!(password.is_some_and(|p| p.expose() == "pw"), "the password that worked comes back");
        assert_eq!(*user.asked.borrow(), [false, true]);
        assert_eq!(sent_unlike(&server.sent, &[None, Some("typo"), Some("pw")]), Vec::<String>::new());
        assert_eq!(stages, [Stage::SshAuth, Stage::Channel, Stage::Tls]);
        assert_eq!(*user.named.borrow(), [Some("c".to_string()), Some("c".to_string())], "the answers are kept under the connection");
    }

    /// A stored password that the server refuses is forgotten before the user is asked, and the
    /// question says that it was not accepted; cancelled, the server's refusal is the error.
    /// A connection test's question names no connection, so its answer is kept nowhere.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_stored_password_is_forgotten_and_asked_again() {
        let secrets = Arc::new(Secrets::session_only("tests"));
        let key = SecretKey::database("c");
        secrets.set(&key, Secret::new("old"), false).unwrap();
        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&[]);
        let (r, _) = run(&mut server, &user, &secrets, Some("old"), "c").await;
        assert_eq!(r.unwrap_err().message, "login failed", "cancelled, the server's refusal ends the login");
        assert_eq!(*user.asked.borrow(), [true]);
        assert!(secrets.get(&key).is_none(), "the refused password is gone");

        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&[]);
        let (r, _) = run(&mut server, &user, &secrets, None, "c").await;
        assert_eq!(r.unwrap_err().message, "no password was given", "none was sent, none was given");

        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&["pw"]);
        let (r, _) = run(&mut server, &user, &secrets, Some("typed"), "").await;
        assert!(r.is_ok());
        assert_eq!(*user.asked.borrow(), [true]);
        assert_eq!(*user.named.borrow(), [None], "a test's answer is kept under no connection");
    }

    /// Three questions at most; then the server's refusal ends the login. A change of how the
    /// driver connects tries again at once, and any other failure asks nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn three_questions_at_most_and_no_question_for_other_failures() {
        let secrets = Arc::new(Secrets::session_only("tests"));
        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&["a", "b", "c", "pw"]);
        let (r, _) = run(&mut server, &user, &secrets, None, "c").await;
        assert_eq!(r.unwrap_err().message, "login failed");
        assert_eq!(*user.asked.borrow(), [false, true, true]);
        assert_eq!(server.sent.len(), 4);

        let mut server = Server { right: "pw", again: 2, sent: Vec::new(), broken: false, asks: false };
        let user = User::new(&[]);
        let (r, _) = run(&mut server, &user, &secrets, Some("pw"), "c").await;
        assert!(r.is_ok());
        assert!(user.asked.borrow().is_empty());
        assert_eq!(sent_unlike(&server.sent, &[Some("pw"), Some("pw"), Some("pw")]), Vec::<String>::new());

        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: true, asks: false };
        let (r, _) = run(&mut server, &user, &secrets, None, "c").await;
        assert_eq!(r.unwrap_err().stage, Stage::Tls);
        assert!(user.asked.borrow().is_empty());
    }

    /// How a [`Failing`] server's attempts end.
    #[derive(Clone, Copy, Debug)]
    enum Ending {
        /// A refused password, which the user is asked for again and does not give.
        Password,
        /// Any other failure.
        Failed,
        /// A question of the driver's, which the user declines.
        Declined,
    }

    /// A server whose every attempt ends with `error`, as `ending` says.
    struct Failing {
        error: DbError,
        ending: Ending,
    }

    impl Login for Failing {
        type Way = ();
        type Client = ();

        async fn open(&mut self, _: &mut (dyn FnMut(Stage) + Send)) -> Result<(), DbError> {
            Ok(())
        }

        async fn attempt(&mut self, _: (), _: Option<&Secret>) -> Result<(), Refusal> {
            let error = self.error.clone();
            Err(match self.ending {
                Ending::Password => Refusal::Password(error),
                Ending::Failed => Refusal::Failed(error),
                Ending::Declined => {
                    let kind = PromptKind::LegacyTls { connection: Some("c".into()), name: "Shop".into(), host: "h".into(), reason: "refused".into() };
                    Refusal::Ask { kind: Box::new(kind), error }
                }
            })
        }

        fn tls(&self, _: &()) -> bool {
            false
        }
    }

    /// An attempt that failed fails at the login, whatever stage the driver read the error as,
    /// unless the driver found the TLS handshake failed; its message and code stay. The error a
    /// driver gives for a server that ends the connection in the middle of the login (as
    /// PostgreSQL's `57P01` and a closed connection read in a session's run) was "connection
    /// lost" before, as was a message the driver did not expect for PostgreSQL.
    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_attempt_fails_at_the_login_unless_at_tls() {
        use Ending::*;
        let secrets = Arc::new(Secrets::session_only("tests"));
        let shutdown = || DbError::new(Stage::Disconnected, "terminating connection due to administrator command").with_sqlstate("57P01");
        let cases = [
            (shutdown(), Failed, Stage::Login),
            (shutdown(), Password, Stage::Login),
            (DbError::new(Stage::Disconnected, "connection closed"), Failed, Stage::Login),
            (DbError::new(Stage::Driver, "unexpected message from server"), Failed, Stage::Login),
            (DbError::new(Stage::Login, "login failed").with_number(18456), Password, Stage::Login),
            (DbError::new(Stage::Tls, "certificate has expired"), Failed, Stage::Tls),
            (DbError::new(Stage::Tls, "tls handshake eof"), Declined, Stage::Tls),
        ];
        for (error, ending, want) in cases {
            let mut server = Failing { error: error.clone(), ending };
            let user = User::new(&[]);
            let first = First { password: Some(Secret::new("pw")), ..First::default() };
            let e = attempts(&secrets, &user, &conn("c"), Some("c"), "u", first, &mut server, &mut |_| {}).await.unwrap_err();
            let case = format!("{:?} {ending:?}: {}", error.stage, error.message);
            assert_eq!(e.stage, want, "{case}");
            assert_eq!((e.message, e.code), (error.message, error.code), "{case}");
        }
    }

    /// A driver that needs the user's leave asks once; allowed, the next attempt goes with the
    /// same password and no password question. Declined, the driver's error ends the login.
    #[tokio::test(flavor = "current_thread")]
    async fn a_question_of_the_driver_goes_on_only_when_allowed() {
        let secrets = Arc::new(Secrets::session_only("tests"));
        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: true };
        let user = User::new(&["allow"]);
        let (r, _) = run(&mut server, &user, &secrets, Some("pw"), "c").await;
        assert!(r.is_ok());
        assert_eq!(user.asked.borrow().len(), 1);
        assert_eq!(sent_unlike(&server.sent, &[Some("pw"), Some("pw")]), Vec::<String>::new());

        let mut server = Server { right: "pw", again: 0, sent: Vec::new(), broken: false, asks: true };
        let user = User::new(&[]);
        let (r, _) = run(&mut server, &user, &secrets, Some("pw"), "c").await;
        assert_eq!(r.unwrap_err().message, "refused");
        assert_eq!(server.sent.len(), 1);
    }
}
