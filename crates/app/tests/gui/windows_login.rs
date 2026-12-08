//! SQL Server's Windows login in the connection form: the login choice under the database, the
//! user and password fields that a Windows login has not, and what goes into the file and to a
//! connection test.

use super::*;

const ERP: &str = "[[connection]]\nid = \"erp\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"localhost\"\nuser = \"report\"\n";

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

/// The login comes after the database. Choosing Windows keeps the keyboard on the choice, and
/// Tab goes from it past where the user and password were; a test sends no password, and
/// saving writes `auth = "windows"` beside the user, which stays for a SQL login later. The
/// form opens again with the Windows login, and choosing the SQL login brings the user back.
#[test]
fn choosing_the_windows_login() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    let rec = r.rec.clone();
    edit_at(&mut r, "Database");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Login"));
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Login"), "the form was laid out again around the choice");
    assert_eq!(r.modal::<ConnForm>().draft.auth, DbAuth::Windows);
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("TLS"), "no user, no password");

    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    let sent = rec.0.lock().unwrap().iter().find_map(|c| match c {
        Command::Test { connection, password, .. } => Some((connection.auth, password.is_none())),
        _ => None,
    });
    assert_eq!(sent, Some((DbAuth::Windows, true)), "a Windows login is tested without a password");

    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("user = \"report\"\nauth = \"windows\"\n"), "{saved}");
    assert_eq!(r.conns().get("erp").unwrap().auth, DbAuth::Windows);

    edit_at(&mut r, "Login");
    assert_eq!(r.modal::<ConnForm>().draft.auth, DbAuth::Windows);
    r.key(NamedKey::ArrowLeft, NONE);
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("User"));
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("user = \"report\"\nauth = \"sql\"\n"), "a written key stays, as the SQL login: {saved}");
    assert_eq!(r.conns().get("erp").unwrap().auth, DbAuth::Sql);
}
