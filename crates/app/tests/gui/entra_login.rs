//! SQL Server's Entra ID logins in the connection form (PLAN-ENTRA section 6): the two choices
//! after the Windows login, the account and tenant of the Azure CLI login, the token field of
//! the pasted one, TLS at `verify`, and what goes into the file, to a connection test and to the
//! keyring (never a token).

use kvero_core::config::TlsMode;

use super::*;

const ERP: &str = "[[connection]]\nid = \"erp\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"erp.database.windows.net\"\n\
                   database = \"erp\"\nuser = \"report\"\n";

fn on_disk(r: &Rig) -> String {
    std::fs::read_to_string(&r.conns().path).unwrap()
}

/// Opens the form for ERP with the keyboard on `field`.
fn edit_at(r: &mut Rig, field: &str) {
    r.sidebar_select(Row::Conn { id: "erp".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    for _ in 0..12 {
        if r.modal::<ConnForm>().focused_field() == Some(field) {
            return;
        }
        r.key(NamedKey::Tab, NONE);
    }
    panic!("Tab never reaches {field}");
}

/// What the tests sent: each connection test's login and secret, and whether any secret was
/// kept.
fn sent(rec: &Recorder) -> (Vec<(DbAuth, Option<String>)>, bool) {
    let commands = rec.0.lock().unwrap();
    let tests = commands
        .iter()
        .filter_map(|c| match c {
            Command::Test { connection, password, .. } => Some((connection.auth, password.as_ref().map(|p| p.expose().to_string()))),
            _ => None,
        })
        .collect();
    let kept = commands.iter().any(|c| matches!(c, Command::Secret(_)));
    (tests, kept)
}

/// The Azure CLI login: after Login come Account and Tenant, then TLS, which has `verify` alone;
/// a test sends no secret and shows the token stage first; saving writes the login, the account
/// and the tenant, and keeps no secret.
#[test]
fn the_azure_cli_login() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    let rec = r.rec.clone();
    edit_at(&mut r, "Login");
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.modal::<ConnForm>().draft.auth, DbAuth::EntraCli);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Login"), "the form was laid out again around the choice");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Account"));
    r.type_text("ann@contoso.com");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Tenant"));
    r.type_text("contoso.onmicrosoft.com");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("TLS"));
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.modal_mut::<ConnForm>().read().tls(), TlsMode::Verify, "verify is the only mode offered");

    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert_eq!(sent(&rec).0, [(DbAuth::EntraCli, None)], "no secret goes with the test: az gets the token");
    let first = r.modal::<ConnForm>().steps().first().map(|s| s.label.clone());
    assert_eq!(first.as_deref(), Some("Sign-in token"), "the token comes before the network");

    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("auth = \"entra-cli\"\ntenant = \"contoso.onmicrosoft.com\"\naccount = \"ann@contoso.com\"\n"), "{saved}");
    assert!(!saved.contains("tls"), "verify is these logins' default: {saved}");
    assert!(!sent(&rec).1, "nothing for the keyring");
}

/// The pasted token: a Token field after Login, whose value goes with a test as its secret,
/// but is neither written nor kept when the form is saved.
#[test]
fn a_pasted_token_goes_with_a_test_only() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    let rec = r.rec.clone();
    edit_at(&mut r, "Login");
    for _ in 0..3 {
        r.key(NamedKey::ArrowRight, NONE);
    }
    assert_eq!(r.modal::<ConnForm>().draft.auth, DbAuth::EntraToken);
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Token"));
    r.type_text("eyJhbGciOiJub25lIn0.e30.pasted");

    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert_eq!(sent(&rec).0, [(DbAuth::EntraToken, Some("eyJhbGciOiJub25lIn0.e30.pasted".to_string()))]);

    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("auth = \"entra-token\"\n") && !saved.contains("pasted"), "{saved}");
    assert!(!sent(&rec).1, "the token is not kept");
}

/// A session an Entra ID login opened says in the status bar whom it signed in as (the account;
/// the tenant is the connection test's to show), and a connection test says both.
#[test]
fn the_status_bar_names_the_account() {
    let Some(mut r) = Rig::builder().connections(&ERP.replace("user = \"report\"\n", "auth = \"entra-cli\"\n")).scripted() else { return };
    let tab = r.tabs()[0].id();
    let signed_in = kvero_engine::SignedIn { account: Some("ann@contoso.com".into()), tenant: Some("cccccccc".into()) };
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: Some("12.0.2000.8".into()),
        database: Some("erp".into()),
        schema: None,
        tls: true,
        legacy_tls: false,
        signed_in: Some(signed_in),
    };
    r.tab_event(tab, TabEvent::Connected(info));
    let status = r.status();
    assert!(status.iter().any(|s| s == "as ann@contoso.com"), "{status:?}");
    assert!(!status.iter().any(|s| s.contains("cccccccc")), "{status:?}");
}
