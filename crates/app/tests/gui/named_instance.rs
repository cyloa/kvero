//! SQL Server named instances in the connection form: `host\INSTANCE` typed into the host field,
//! as in a connection string, goes into the profile's `instance`, and an empty port means the
//! SQL Server Browser gives it.

use super::*;

const ERP: &str = "[[connection]]\nid = \"erp\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"sql.acme.example\"\nuser = \"report\"\n";

fn on_disk(r: &Rig) -> String {
    std::fs::read_to_string(&r.conns().path).unwrap()
}

fn edit(r: &mut Rig) {
    r.sidebar_select(Row::Conn { id: "erp".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    for _ in 0..10 {
        if r.modal::<ConnForm>().focused_field() == Some("Host and port") {
            return;
        }
        r.key(NamedKey::Tab, NONE);
    }
    panic!("Tab never reaches the host field");
}

/// Typing an instance empties the default port (that is the default instance's); saved, the
/// file has the host and the instance apart and no port. The form shows them as typed again,
/// and a port given then is kept beside the instance.
#[test]
fn an_instance_typed_into_the_host() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    edit(&mut r);
    assert_eq!(r.modal::<ConnForm>().host_and_port(), Some(("sql.acme.example".into(), "1433".into())));
    r.key(NamedKey::End, NONE);
    r.type_text("\\SALES");
    assert_eq!(r.modal::<ConnForm>().host_and_port(), Some(("sql.acme.example\\SALES".into(), String::new())), "the port field is emptied");
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("host = \"sql.acme.example\"\n") && saved.contains("instance = \"SALES\""), "{saved}");
    assert!(!saved.lines().any(|l| l.starts_with("port")), "no port: {saved}");
    let c = r.conns().get("erp").unwrap().clone();
    assert_eq!((c.instance(), c.effective_port()), (Some("SALES"), Some(kvero_core::config::Port::FromBrowser("SALES"))));

    edit(&mut r);
    assert_eq!(r.modal::<ConnForm>().host_and_port(), Some(("sql.acme.example\\SALES".into(), String::new())));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("Port"));
    r.type_text("50000");
    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let saved = on_disk(&r);
    assert!(saved.contains("port = 50000") && saved.contains("instance = \"SALES\""), "{saved}");
}
