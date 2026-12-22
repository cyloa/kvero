//! The logins that send no password of Kvero's and still give something away to whatever server
//! the connection names: SQL Server's Windows login, which signs the Windows user in there, and
//! an `entra-cli` login, whose token opens every Azure SQL database of the account.
//!
//! `connections.toml` is read again when it changes, and it may live in a synced folder, so the
//! user is asked before either goes to a server it has not gone to with their word
//! ([`allowed`]): a Windows login where its target changed ([`kvero_core::targets`]), an Entra
//! ID token at each host that is not one of Azure SQL's own. "Yes" is recorded beside the
//! targets of the kept passwords. An MCP tab's connect is refused instead.

use kvero_core::config::{Connection, DbAuth};
use kvero_core::driver::{DbError, Obstacle, Stage};
use kvero_core::targets::{Credential, Moved, Place, Target};

use crate::prompt::{Answer, PromptKind};
use crate::session::{ConnectCtx, ConnectFor, given_elsewhere};

/// Whether `conn`'s login may go to the server it names: at once for a login by password (the
/// login itself sees to that) or by a pasted token (pasting it is the answer), else as the user
/// said before or says now. Before the Azure CLI runs and before every step over the network.
pub(crate) async fn allowed(ctx: &ConnectCtx, conn: &Connection) -> Result<(), DbError> {
    let auth = conn.auth();
    // A test goes to the server typed in the form, with what the saved connection has.
    let id = match &ctx.purpose {
        ConnectFor::Test { saved, .. } => saved.clone(),
        _ => Some(conn.id.clone()).filter(|id| !id.is_empty()),
    };
    let (to, given, stage) = match auth {
        DbAuth::Sql | DbAuth::EntraToken => return Ok(()),
        DbAuth::Windows => {
            let to = Target::of(conn, &ctx.ssh_profiles);
            let given = match &ctx.saved_target {
                Some((DbAuth::Windows, saved)) => saved.clone(),
                // The user chose this login in the form just now, for the server it shows.
                _ if ctx.purpose.is_test() => return Ok(()),
                _ => to.clone(),
            };
            (to, given, Stage::Login)
        }
        DbAuth::EntraCli => {
            let to = Target::entra(conn);
            if to.is_azure_sql() {
                return Ok(());
            }
            (to.clone(), to, Stage::Token)
        }
    };
    let credential = id.clone().map(if auth == DbAuth::Windows { Credential::Windows } else { Credential::Entra });
    let recorded = match credential.clone() {
        Some(c) => {
            let secrets = ctx.secrets.clone();
            tokio::task::spawn_blocking(move || secrets.record().get(&c)).await.ok().flatten()
        }
        None => None,
    };
    if recorded.as_ref().is_some_and(|r| r.fits(&given)) {
        return Ok(());
    }
    // A Windows login goes nowhere unasked but where it is recorded; an Entra ID token does (to
    // Azure SQL), so no record says nothing.
    let moved = (auth == DbAuth::Windows || recorded.is_some()).then_some(Moved { from: recorded });
    let place = Place { target: to.clone(), moved };
    if !ctx.purpose.asks_moved() {
        if auth == DbAuth::Windows {
            return Err(given_elsewhere(stage, &place, "Windows login"));
        }
        let why =
            format!("{} is not known to be one of Azure SQL's own servers: open the connection in Kvero once to let its Entra ID token go there", to.address());
        return Err(DbError::new(stage, why).with_obstacle(Some(Obstacle::GivenElsewhere)));
    }
    let kind = PromptKind::HandOver { name: conn.name.clone(), auth, place: Box::new(place.clone()), kept: credential.is_some() };
    let ask = async {
        if !matches!(ctx.prompts.ask(kind).await, Answer::Allow { .. }) {
            return false;
        }
        if let Some(c) = credential {
            let (secrets, to) = (ctx.secrets.clone(), to.clone());
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || secrets.record().note(&c, Some(to))).await {
                log::warn!("the record of the servers logins may go to could not be written: {e}");
            }
        }
        true
    };
    // The tabs of a restored session that need the answer at once share one question.
    let question = (None, format!("{} login of {}", auth.key(), id.unwrap_or_default()), place.to_note());
    if ctx.script_runs.answer(question, ask).await { Ok(()) } else { Err(DbError::new(stage, format!("the login was not allowed to go to {}", to.address()))) }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::Ordering;

    use kvero_core::config::{SshProfile, TlsMode};
    use kvero_core::driver::Engine;

    use super::*;
    use crate::script::tests::{Asked, asking};

    /// A connect context whose record of the targets is in `dir`, made for the profiles of its
    /// first start.
    fn started(dir: &Path, connections: &[Connection], ssh: Vec<SshProfile>) -> (ConnectCtx, Asked) {
        let (ctx, asked) = asking(dir, Vec::new(), ssh);
        ctx.secrets.record_at(Some(dir.join("credential-targets")), connections, &ctx.ssh_profiles).unwrap();
        (ctx, asked)
    }

    fn conn(auth: DbAuth, host: &str) -> Connection {
        Connection { id: "erp".into(), name: "ERP".into(), host: Some(host.into()), auth, ..Connection::new(Engine::Mssql) }
    }

    /// Whether the connect went on, and how many questions it asked.
    async fn goes(ctx: &ConnectCtx, asked: &Asked, conn: &Connection) -> (bool, usize) {
        let before = asked.questions().len();
        let ok = allowed(ctx, conn).await.is_ok();
        (ok, asked.questions().len() - before)
    }

    const ASKED: (bool, usize) = (true, 1);
    const REFUSED: (bool, usize) = (false, 1);
    const UNASKED: (bool, usize) = (true, 0);

    /// A Windows login goes on as before to the server it had at the first start with the
    /// record. Once the connection names another server, SSH host or a weaker TLS mode, the user
    /// is asked, once, and "No" stops the connect; a stricter TLS mode asks nothing.
    #[tokio::test]
    async fn a_windows_login_asks_before_it_goes_to_another_server() {
        let dir = tempfile::tempdir().unwrap();
        let old = conn(DbAuth::Windows, "sql01");
        let jump = SshProfile { name: "jump".into(), host: "jump.example".into(), ..SshProfile::default() };
        let (ctx, asked) = started(dir.path(), std::slice::from_ref(&old), vec![jump]);
        assert_eq!(goes(&ctx, &asked, &old).await, UNASKED);
        assert_eq!(goes(&ctx, &asked, &Connection { tls: Some(TlsMode::Verify), ..old.clone() }).await, UNASKED);

        let new = conn(DbAuth::Windows, "elsewhere.example");
        asked.refuse.store(true, Ordering::Relaxed);
        assert_eq!(goes(&ctx, &asked, &new).await, REFUSED);
        assert_eq!(allowed(&ctx, &new).await.unwrap_err().message, "the login was not allowed to go to elsewhere.example:1433");
        asked.refuse.store(false, Ordering::Relaxed);
        assert_eq!(goes(&ctx, &asked, &new).await, ASKED, "No is not kept");
        let PromptKind::HandOver { name, auth, place, kept } = asked.questions().pop().unwrap() else { panic!("another question") };
        assert_eq!((name.as_str(), auth, kept), ("ERP", DbAuth::Windows, true));
        let said = place.moved_text("Windows login").unwrap();
        assert_eq!(said, "The Windows login was given for sql01:1433, and the login now goes to elsewhere.example:1433. It was not sent there.");
        assert_eq!(goes(&ctx, &asked, &new).await, UNASKED, "Yes is");
        assert_eq!(goes(&ctx, &asked, &old).await, ASKED, "one server at a time");

        assert_eq!(goes(&ctx, &asked, &Connection { ssh: Some("jump".into()), ..old.clone() }).await, ASKED);
        assert_eq!(goes(&ctx, &asked, &Connection { id: "new".into(), ..old.clone() }).await, ASKED, "a connection that came with the file");
    }

    /// An Entra ID token goes to Azure SQL's own servers without a question, whatever the
    /// connection named before, and to any other server once the user said so, one at a time.
    #[tokio::test]
    async fn an_entra_token_asks_at_each_server_that_is_not_azures() {
        let dir = tempfile::tempdir().unwrap();
        let entra = |host: &str| conn(DbAuth::EntraCli, host);
        let own = entra("sql.acme.example");
        let (ctx, asked) = started(dir.path(), std::slice::from_ref(&own), Vec::new());
        for host in ["shop.database.windows.net", "shop.database.usgovcloudapi.net", "shop.database.chinacloudapi.cn"] {
            assert_eq!(goes(&ctx, &asked, &entra(host)).await, UNASKED, "{host}");
        }
        asked.refuse.store(true, Ordering::Relaxed);
        assert_eq!(goes(&ctx, &asked, &own).await, REFUSED, "also when it was there before the record");
        asked.refuse.store(false, Ordering::Relaxed);
        assert_eq!(goes(&ctx, &asked, &own).await, ASKED);
        assert_eq!(goes(&ctx, &asked, &own).await, UNASKED);
        assert_eq!(goes(&ctx, &asked, &entra("shop.database.windows.net.acme.example")).await, ASKED);
        assert_eq!(goes(&ctx, &asked, &entra("shop.database.windows.net")).await, UNASKED);
        let own_ca = Connection { tls_ca: Some("/synced/ca.pem".into()), ..entra("shop.database.windows.net") };
        assert_eq!(goes(&ctx, &asked, &own_ca).await, ASKED, "a CA of the file's own can prove any name");
        // A pasted token is asked for where it goes, and a password has its own question.
        assert_eq!(goes(&ctx, &asked, &conn(DbAuth::EntraToken, "sql.acme.example")).await, UNASKED);
        assert_eq!(goes(&ctx, &asked, &conn(DbAuth::Sql, "sql.acme.example")).await, UNASKED);
    }

    /// An MCP tab's connect is refused where the user would be asked, saying what to do, and
    /// goes on once they said yes in a tab of their own.
    #[tokio::test]
    async fn an_mcp_tab_is_refused_and_asks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut ctx, asked) = started(dir.path(), &[conn(DbAuth::Windows, "sql01")], Vec::new());
        let cases = [
            (DbAuth::Windows, Stage::Login, "It was not sent there. Open the connection in Kvero once to log in there."),
            (
                DbAuth::EntraCli,
                Stage::Token,
                "sql.acme.example is not known to be one of Azure SQL's own servers: open the connection in Kvero once to let its Entra ID token go there",
            ),
        ];
        for (auth, stage, why) in cases {
            let c = conn(auth, "sql.acme.example");
            ctx.purpose = ConnectFor::Mcp;
            let e = allowed(&ctx, &c).await.unwrap_err();
            assert_eq!((e.stage, e.obstacle), (stage, Some(Obstacle::GivenElsewhere)));
            assert!(e.message.ends_with(why), "{}", e.message);
            assert_eq!(asked.questions().len(), usize::from(auth == DbAuth::EntraCli), "nobody asked");
            ctx.purpose = ConnectFor::Tab;
            assert_eq!(goes(&ctx, &asked, &c).await, ASKED);
            ctx.purpose = ConnectFor::Mcp;
            assert_eq!(goes(&ctx, &asked, &c).await, UNASKED);
        }
    }

    /// The form's test: the user typed the server, so a Windows login goes there without a
    /// question, unless the file moved the saved connection before. An Entra ID token asks at a
    /// server that is not Azure's all the same, each time while the connection is not saved.
    #[tokio::test]
    async fn a_forms_test_goes_where_the_user_typed() {
        let dir = tempfile::tempdir().unwrap();
        let saved = conn(DbAuth::Windows, "sql01");
        let (mut ctx, asked) = started(dir.path(), std::slice::from_ref(&saved), Vec::new());
        let typed = conn(DbAuth::Windows, "sql02");
        ctx.purpose = ConnectFor::Test { saved: None, password: None };
        assert_eq!(goes(&ctx, &asked, &typed).await, UNASKED);
        let entra = conn(DbAuth::EntraCli, "sql.acme.example");
        assert_eq!(goes(&ctx, &asked, &entra).await, ASKED);
        assert!(matches!(asked.questions().pop(), Some(PromptKind::HandOver { kept: false, .. })));
        assert_eq!(goes(&ctx, &asked, &entra).await, ASKED);

        ctx.purpose = ConnectFor::Test { saved: Some("erp".into()), password: None };
        ctx.saved_target = Some((DbAuth::Windows, Target::of(&saved, &[])));
        assert_eq!(goes(&ctx, &asked, &typed).await, UNASKED);
        let elsewhere = Target::of(&conn(DbAuth::Windows, "elsewhere.example"), &[]);
        ctx.saved_target = Some((DbAuth::Sql, elsewhere.clone()));
        assert_eq!(goes(&ctx, &asked, &typed).await, UNASKED, "a Windows login only since the form");
        ctx.saved_target = Some((DbAuth::Windows, elsewhere));
        assert_eq!(goes(&ctx, &asked, &typed).await, ASKED);
    }
}
