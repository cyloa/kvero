//! Outdated TLS: the engine's question when a SQL Server refused the TLS handshake, and where an
//! answer with "save" goes (the profile, or the form whose test asked).

use super::*;

const ERP: &str = "[[connection]]\nid = \"erp\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"sql.acme.example\"\nuser = \"report\"\n";

fn question(connection: &str) -> PromptKind {
    PromptKind::LegacyTls {
        connection: (!connection.is_empty()).then(|| connection.into()),
        name: "ERP".into(),
        host: "sql.acme.example".into(),
        reason: "tls handshake eof".into(),
    }
}

fn answers(rec: &Recorder) -> Vec<String> {
    rec.0.lock().unwrap().iter().filter(|c| matches!(c, Command::Answer { .. })).map(|c| format!("{c:?}")).collect()
}

fn on_disk(r: &Rig) -> String {
    std::fs::read_to_string(&r.conns().path).unwrap()
}

/// Enter does not allow outdated TLS: Cancel has the focus. "Allow once" lets this login go on
/// and saves nothing; "Allow and save" puts `tls_legacy` into the profile as well, and says so.
#[test]
fn allowing_outdated_tls_once_or_for_good() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    let rec = r.rec.clone();

    r.event(Event::Prompt { prompt: 1, kind: question("erp") });
    let d = r.modal::<PromptDialog>();
    assert!(d.title().contains("sql.acme.example refused the TLS handshake"), "{}", d.title());
    assert_eq!(d.focused_button(), Some("Cancel"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(answers(&rec), [format!("{:?}", Command::Answer { prompt: 1, answer: Answer::Cancel })]);

    r.event(Event::Prompt { prompt: 2, kind: question("erp") });
    r.tab_to::<PromptDialog>("Allow once");
    r.key(NamedKey::Enter, NONE);
    assert!(answers(&rec)[1].contains("Allow { remember: false }"), "{:?}", answers(&rec));
    assert!(!r.conns().get("erp").unwrap().tls_legacy);
    assert!(!on_disk(&r).contains("tls_legacy"), "{}", on_disk(&r));

    r.event(Event::Prompt { prompt: 3, kind: question("erp") });
    r.tab_to::<PromptDialog>("Allow and save");
    r.key(NamedKey::Enter, NONE);
    assert!(answers(&rec)[2].contains("Allow { remember: true }"), "{:?}", answers(&rec));
    assert!(r.conns().get("erp").unwrap().tls_legacy);
    assert!(on_disk(&r).contains("tls_legacy = true"), "{}", on_disk(&r));
    assert!(r.notice().is_some_and(|n| n.contains("ERP allows outdated TLS")), "{:?}", r.notice());
}

/// Asked during the connection form's test, "Allow and save" ticks the form's box and leaves
/// the file alone: saving the form keeps it, which saving the file under the form would undo.
#[test]
fn allowing_outdated_tls_in_a_test_goes_into_the_form() {
    let Some(mut r) = Rig::builder().connections(ERP).scripted() else { return };
    r.sidebar_select(Row::Conn { id: "erp".into(), grouped: false });
    r.key(NamedKey::F2, NONE);
    r.tab_to::<ConnForm>("Test");
    r.key(NamedKey::Space, NONE);
    assert!(r.modal::<ConnForm>().test.is_some());

    r.event(Event::Prompt { prompt: 1, kind: question("erp") });
    r.tab_to::<PromptDialog>("Allow and save");
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<ConnForm>().is_some());
    assert!(!on_disk(&r).contains("tls_legacy"), "not before the form is saved: {}", on_disk(&r));
    assert!(r.modal_mut::<ConnForm>().read().tls_legacy, "the form's box is ticked");

    // A test of a new profile has no id: the answer goes into the form all the same.
    r.event(Event::Prompt { prompt: 2, kind: question("") });
    assert_eq!(r.modal::<PromptDialog>().focused_button(), Some("Cancel"));
    r.tab_to::<PromptDialog>("Allow in the form");
    r.key(NamedKey::Enter, NONE);

    r.tab_to::<ConnForm>("Save");
    r.key(NamedKey::Space, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert!(on_disk(&r).contains("tls_legacy = true"), "{}", on_disk(&r));
}
