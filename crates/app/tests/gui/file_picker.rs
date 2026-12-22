//! Browse…: the system's file dialog beside every field that takes a file. The dialog is the
//! rig's ([`FileDialogs`]): a test reads what the app asked for and answers it; none shows on
//! the desktop.

use std::path::{Path, PathBuf};

use kvero_platform::picker::{Answer as Picked, FileType, Purpose};

use super::*;

/// Opens a new connection's form on SQLite, the fourth engine.
fn new_sqlite(r: &mut Rig) {
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    for _ in 0..3 {
        r.key(NamedKey::ArrowRight, NONE);
    }
}

/// Opens the form of profile `id`, as F2 in the sidebar does.
fn edit(r: &mut Rig, id: &str) {
    r.sidebar_select(Row::Conn { id: id.into(), grouped: false });
    r.key(NamedKey::F2, NONE);
}

/// Opens a new SSH profile's form from the connection form on top, or a script's.
fn open_from_form(r: &mut Rig, button: &str) {
    r.tab_to::<ConnForm>(button);
    r.key(NamedKey::Space, NONE);
}

/// The value of the field `label` of a form and what it says under it.
fn field<B: Copy>(d: &FormDialog<B>, label: &str) -> (String, Option<String>) {
    let i = d.form.find(label).unwrap_or_else(|| panic!("no field {label}"));
    (d.form.value(i), d.form.message(i).map(str::to_string))
}

fn shown(path: &Path) -> String {
    kvero::files::display(path)
}

/// Runs a query with a time and a number, and shows it as a chart.
fn charted() -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite_conn("lite", "Lite", "hits.sqlite", "")).start()?;
    sqlite_file(r.dir.path(), "hits.sqlite");
    r.run_to_end("SELECT 'a' AS name, 1 AS n UNION ALL SELECT 'b', 2 UNION ALL SELECT 'c', 3");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    Some(r)
}

/// Picks `label` in the chart's menu.
fn chart_menu(r: &mut Rig, label: &str) {
    super::chart::more_menu(r);
    r.menu_pick(label);
}

/// Clicks Browse… of the `K` on top, then asks again with Ctrl+O: the same dialog both times.
/// What it was asked for: the purpose, the folder, the name and the kinds of file.
fn browse<K: Browses>(r: &mut Rig, d: &FileDialogs) -> (Purpose, PathBuf, String, Vec<FileType>) {
    r.click_browse::<K>();
    let asked = d.last();
    r.answer_dialog(d, Picked::Cancelled);
    let before = d.count();
    r.chord("o", M::CONTROL);
    assert_eq!((d.count(), d.last()), (before + 1, asked.clone()), "Ctrl+O is the button's key");
    r.answer_dialog(d, Picked::Cancelled);
    assert!(!asked.title.is_empty());
    (asked.purpose, asked.folder.unwrap(), asked.name, asked.types)
}

fn types(name: &str, extensions: &[&str]) -> FileType {
    FileType::new(name, extensions)
}

/// Every input that takes a file has Browse…, by a click and with Ctrl+O: opening and saving,
/// both pictures, the export, a SQLite file, the CA certificates, an SSH key and a script's
/// program. The dialog starts where the field points and offers what fits it.
#[test]
fn every_field_that_takes_a_file_has_browse() {
    let Some(mut r) = charted() else { return };
    let dir = r.dir.path().to_path_buf();
    let d = r.file_dialogs();
    chart_menu(&mut r, "Save the picture…");
    let name = r.modal::<PathPrompt>().text().rsplit('/').next().unwrap().to_string();
    assert_eq!(browse::<PathPrompt>(&mut r, &d), (Purpose::Save, dir.clone(), name, vec![types("PNG pictures", &["png"])]));
    r.key(NamedKey::Escape, NONE);
    chart_menu(&mut r, "Save the picture as SVG…");
    assert_eq!(browse::<PathPrompt>(&mut r, &d).3, [types("SVG pictures", &["svg"])]);
    r.key(NamedKey::Escape, NONE);
    r.chord("e", M::CONTROL);
    assert_eq!(browse::<ExportForm>(&mut r, &d), (Purpose::Save, dir.clone(), "result.csv".into(), vec![types("CSV files", &["csv"])]));
    r.modal_mut::<ExportForm>().set_format(kvero::export::Format::JsonLines);
    assert_eq!(browse::<ExportForm>(&mut r, &d).3[0].extensions, ["jsonl"]);
    r.key(NamedKey::Escape, NONE);
    r.focus(Focus::Editor);
    r.chord("o", M::CONTROL);
    let queries = vec![types("SQL files", &["sql"]), types("KQL files", &["kql", "csl"])];
    assert_eq!(browse::<PathPrompt>(&mut r, &d), (Purpose::Open, dir.clone(), String::new(), queries));
    r.key(NamedKey::Escape, NONE);
    r.chord("s", M::CONTROL);
    set_path(&mut r, "sub/report");
    std::fs::create_dir(dir.join("sub")).unwrap();
    assert_eq!(browse::<PathPrompt>(&mut r, &d), (Purpose::Save, dir.join("sub"), "report".into(), vec![types("SQL files", &["sql"])]));
    r.key(NamedKey::Escape, NONE);

    new_sqlite(&mut r);
    let (purpose, folder, name, kinds) = browse::<ConnForm>(&mut r, &d);
    assert_eq!((purpose, folder, name.as_str()), (Purpose::Open, dir.clone(), ""), "an empty field starts where files were used last");
    assert!(kinds[0].extensions.contains(&"sqlite".to_string()));
    r.key(NamedKey::Escape, NONE);

    // The connection form's other engines have no file, so their Ctrl+O does nothing.
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    assert_eq!(r.modal::<ConnForm>().browse_rect(), None);
    let before = d.count();
    r.chord("o", M::CONTROL);
    assert_eq!(d.count(), before);
    open_from_form(&mut r, "SSH profile…");
    let (purpose, _, name, kinds) = browse::<SshForm>(&mut r, &d);
    assert_eq!((purpose, name.as_str(), kinds.len()), (Purpose::Open, "", 0));
    r.key(NamedKey::Escape, NONE);
    open_from_form(&mut r, "Script…");
    assert_eq!(browse::<ScriptForm>(&mut r, &d), (Purpose::Open, dir, String::new(), Vec::new()));
}

/// The CA certificates of a test server's connection, the one other file of a connection.
#[test]
fn the_ca_certificates_have_browse() {
    let logs = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\nendpoint = \"https://127.0.0.1:8443\"\ntls_ca = \"$DIR/ca.pem\"\n";
    let Some(mut r) = Rig::builder().connections(logs).scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    std::fs::write(dir.join("other.crt"), "").unwrap();
    let d = r.file_dialogs();
    edit(&mut r, "logs");
    let (purpose, folder, name, kinds) = browse::<ConnForm>(&mut r, &d);
    assert_eq!((purpose, folder, name.as_str()), (Purpose::Open, dir.clone(), "ca.pem"));
    assert_eq!(kinds, [types("Certificates", &["pem", "crt", "cer"])]);
    r.chord("o", M::CONTROL);
    r.choose_file(&d, dir.join("other.crt"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.conns().file.connection("logs").unwrap().tls_ca.as_deref(), Some(shown(&dir.join("other.crt")).as_str()));
}

/// Where the system has no dialog the forms are as they were: no button, and Ctrl+O nothing.
/// This is also how every rig starts, so that no test can reach the desktop's.
#[test]
fn without_a_system_dialog_there_is_no_browse() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    r.chord("o", M::CONTROL);
    assert_eq!(r.modal::<PathPrompt>().browse_rect(), None);
    r.chord("o", M::CONTROL);
    r.type_text("x");
    assert!(r.modal::<PathPrompt>().text().ends_with("/x"));
    r.key(NamedKey::Escape, NONE);
    new_sqlite(&mut r);
    assert_eq!(r.modal::<ConnForm>().browse_rect(), None);
}

/// A file chosen for Open is open at once, as the dialog's own button said; one that cannot be
/// read leaves the prompt with its path and the reason. Cancelling changes nothing.
#[test]
fn a_file_chosen_opens_at_once() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    let file = dir.join("Umsätze 50% (1).sql");
    std::fs::write(&file, "SELECT 'chosen'").unwrap();
    let d = r.file_dialogs();
    r.chord("o", M::CONTROL);
    let before = r.modal::<PathPrompt>().text();
    let held = kvero_ui::widgets::KeyInput { key: kvero_ui::window::Key::Character("o".into()), text: None, mods: M::CONTROL, repeat: true };
    r.send(Input::Key(held));
    assert_eq!(d.count(), 0, "the key that opened the prompt, held down, stops there");
    r.chord("o", M::CONTROL);
    r.answer_dialog(&d, Picked::Cancelled);
    let p = r.modal::<PathPrompt>();
    assert_eq!((p.text(), p.notes().len()), (before, 0));

    r.chord("o", M::CONTROL);
    r.choose_file(&d, dir.join("gone.sql"));
    let p = r.modal::<PathPrompt>();
    assert_eq!(p.text(), shown(&dir.join("gone.sql")));
    assert!(p.notes()[0].text.contains("gone.sql"), "{:?}", p.notes());

    r.chord("o", M::CONTROL);
    assert_eq!(d.last().name, "gone.sql", "the next one starts at the field again");
    r.choose_file(&d, &file);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.tab().editor().text(), "SELECT 'chosen'");
    assert_eq!(r.tab().file(), Some(file.as_path()));
    // The prompt starts in its folder from now on, and so does the dialog.
    r.chord("o", M::CONTROL);
    r.chord("o", M::CONTROL);
    assert_eq!(d.last().folder, Some(dir));
}

/// A file whose name is not text opens all the same.
#[cfg(target_os = "linux")]
#[test]
fn a_file_whose_name_is_not_text_opens() {
    use std::os::unix::ffi::OsStrExt;
    let Some(mut r) = Rig::builder().scripted() else { return };
    let file = r.dir.path().join(std::ffi::OsStr::from_bytes(b"old\xff.sql"));
    if std::fs::write(&file, "SELECT 'latin'").is_err() {
        return;
    }
    let d = r.file_dialogs();
    r.chord("o", M::CONTROL);
    r.chord("o", M::CONTROL);
    r.choose_file(&d, &file);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(r.tab().file(), Some(file.as_path()));
    // A connection keeps its file as text, so there it is refused, and the field stays.
    new_sqlite(&mut r);
    r.chord("o", M::CONTROL);
    r.choose_file(&d, &file);
    let (text, said) = field(r.modal::<ConnForm>().dialog(), "File");
    assert_eq!(text, "");
    assert!(said.unwrap().contains("name cannot be kept"));
}

/// The dialog for saving asks about replacing a file itself: the one chosen there is replaced
/// without a second question. A path typed asks as before, and so does the file that is
/// another one once the extension is added.
#[test]
fn a_file_chosen_to_save_to_is_not_asked_about_again() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    let d = r.file_dialogs();
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    std::fs::write(dir.join("old.sql"), "old").unwrap();
    std::fs::write(dir.join("typed.sql"), "old").unwrap();
    r.type_text("SELECT 1");
    r.chord("s", M::CONTROL);
    r.chord("o", M::CONTROL);
    r.choose_file(&d, dir.join("old.sql"));
    assert!(r.no_modal(), "saved at once; notice {:?}", r.notice());
    assert_eq!(read("old.sql"), "SELECT 1");

    r.chord("S", M::CONTROL | M::SHIFT);
    set_path(&mut r, &shown(&dir.join("typed.sql")));
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })), "typed");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(read("typed.sql"), "old");

    // "typed" is not there, so the dialog asked nothing; with .sql it is a file that is.
    r.chord("o", M::CONTROL);
    r.choose_file(&d, dir.join("typed"));
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(read("typed.sql"), "old");

    // One that cannot be written leaves the prompt, with the reason.
    r.chord("o", M::CONTROL);
    r.choose_file(&d, dir.join("no such folder").join("x.sql"));
    let p = r.modal::<PathPrompt>();
    assert!(p.text().ends_with("no such folder/x.sql") && !p.notes().is_empty());
}

/// Saving to the tab's own file, chosen in the dialog, still asks when another program changed
/// it: the dialog cannot know that.
#[test]
fn the_tabs_own_file_changed_on_disk_is_asked_about() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let file = r.dir.path().join("own.sql");
    std::fs::write(&file, "SELECT 1").unwrap();
    let d = r.file_dialogs();
    r.chord("o", M::CONTROL);
    r.chord("o", M::CONTROL);
    r.choose_file(&d, &file);
    r.type_text("x");
    std::fs::write(&file, "SELECT 'theirs'").unwrap();
    r.chord("S", M::CONTROL | M::SHIFT);
    r.chord("o", M::CONTROL);
    assert_eq!(d.last().name, "own.sql");
    r.choose_file(&d, &file);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::Overwrite { .. })));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "SELECT 'theirs'");
}

/// The chart's picture is saved at once too, over a file the dialog asked about.
#[test]
fn a_picture_is_saved_where_the_dialog_said() {
    let Some(mut r) = charted() else { return };
    let file = r.dir.path().join("chart.png");
    std::fs::write(&file, "old").unwrap();
    let d = r.file_dialogs();
    chart_menu(&mut r, "Save the picture…");
    r.chord("o", M::CONTROL);
    r.choose_file(&d, &file);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert!(std::fs::read(&file).unwrap().starts_with(b"\x89PNG"));
}

/// The export's dialog only fills the field, as the options are still to be chosen; Export
/// replaces the file the dialog asked about, and asks about one of another format's name.
#[test]
fn an_export_goes_on_after_the_dialog() {
    let Some(mut r) = charted() else { return };
    let dir = r.dir.path().to_path_buf();
    for name in ["out.csv", "out.tsv"] {
        std::fs::write(dir.join(name), "old").unwrap();
    }
    let d = r.file_dialogs();
    r.chord("e", M::CONTROL);
    r.click_browse::<ExportForm>();
    r.choose_file(&d, dir.join("out.csv"));
    assert_eq!(r.modal::<ExportForm>().path_text(), shown(&dir.join("out.csv")));
    r.modal_mut::<ExportForm>().set_format(kvero::export::Format::Tsv);
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::ExportOverwrite(_))), "out.tsv is another file");
    r.key(NamedKey::Escape, NONE);
    r.modal_mut::<ExportForm>().set_format(kvero::export::Format::Csv);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    wait_export(&mut r);
    assert!(std::fs::read_to_string(dir.join("out.csv")).unwrap().starts_with("name"));
    assert_eq!(std::fs::read_to_string(dir.join("out.tsv")).unwrap(), "old");
}

/// The file chosen for a connection is what typing it would be: the error under the field goes,
/// the button stays as the form is laid out again, and saving keeps the path. The next form
/// starts in that folder.
#[test]
fn a_file_chosen_for_a_connection_is_saved_with_it() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    std::fs::create_dir(dir.join("data")).unwrap();
    let file = dir.join("data").join("Shop 1.sqlite");
    std::fs::write(&file, "").unwrap();
    let d = r.file_dialogs();
    new_sqlite(&mut r);
    r.modal_mut::<ConnForm>().set_name("Shop file");
    r.key(NamedKey::Enter, NONE);
    assert!(field(r.modal::<ConnForm>().dialog(), "File").1.is_some(), "a file is needed");
    r.tab_to::<ConnForm>("Browse…");
    r.key(NamedKey::Space, NONE);
    r.choose_file(&d, &file);
    let f = r.modal::<ConnForm>();
    assert_eq!(field(f.dialog(), "File"), (shown(&file), None));
    assert_eq!(f.focused_field(), Some("File"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let kept = |r: &Rig| r.conns().file.connections().iter().find(|c| c.name == "Shop file").and_then(|c| c.database.clone());
    assert_eq!(kept(&r), Some(shown(&file)));

    new_sqlite(&mut r);
    r.click_browse::<ConnForm>();
    assert_eq!(d.last().folder, Some(dir.join("data")));
}

/// The SSH key's field takes the file, and its button stays after a script was made over the
/// form, which lays it out again.
#[test]
fn a_key_chosen_goes_into_the_ssh_profile() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let key = r.dir.path().join("id_ed25519");
    std::fs::write(&key, "").unwrap();
    let d = r.file_dialogs();
    r.focus(Focus::Sidebar);
    r.chord("n", M::CONTROL);
    open_from_form(&mut r, "SSH profile…");
    r.tab_to::<SshForm>("Script…");
    r.key(NamedKey::Space, NONE);
    let f = r.modal_mut::<ScriptForm>();
    f.set("Name", "vpn");
    f.set("Command", "vpn-up");
    r.key(NamedKey::Enter, NONE);
    r.click_browse::<SshForm>();
    r.choose_file(&d, &key);
    assert_eq!(r.modal::<SshForm>().read().key, Some(shown(&key)));
}

/// The program chosen takes the place of the one in the command, quoted as the form reads it
/// back; its arguments stay.
#[test]
fn a_program_chosen_keeps_the_scripts_arguments() {
    let conns = "[script.fw]\nrun = [\"/old/allow-me\", \"--rule\", \"my rule\"]\n\n[[connection]]\nid = \"shop\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db.shop\"\nbefore = \"fw\"\n";
    let Some(mut r) = Rig::builder().connections(conns).scripted() else { return };
    let tool = r.dir.path().join("my \"tools\" 1");
    let d = r.file_dialogs();
    edit(&mut r, "shop");
    open_from_form(&mut r, "Script…");
    r.click_browse::<ScriptForm>();
    r.choose_file(&d, &tool);
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<ConnForm>().is_some(), "{:?}", r.notice());
    assert_eq!(r.conns().file.script("fw").unwrap().run, [shown(&tool), "--rule".into(), "my rule".into()]);
}

/// One dialog at a time: Browse… while one shows says so, and only until it is answered. The
/// form that closes takes its dialog along, and an answer already on its way changes nothing,
/// also not another form of the same kind; nor does a field that is no longer there.
#[test]
fn one_dialog_which_goes_with_its_form() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    std::fs::write(dir.join("a.sql"), "SELECT 'a'").unwrap();
    let d = r.file_dialogs();
    r.chord("o", M::CONTROL);
    r.chord("o", M::CONTROL);
    r.chord("o", M::CONTROL);
    assert_eq!(d.count(), 1);
    assert!(r.modal::<PathPrompt>().notes()[0].text.contains("open already"));
    // The window goes on meanwhile: typing, the clock, the way out.
    r.type_text("rep");
    r.pass(Duration::from_secs(3 * 3600));
    let now = r.now();
    r.wake(now);
    assert_eq!(d.showing(), Some(1));
    r.answer_dialog(&d, Picked::Cancelled);
    let p = r.modal::<PathPrompt>();
    assert!(p.notes().is_empty() && p.text().ends_with("rep"));

    r.chord("o", M::CONTROL);
    r.key(NamedKey::Escape, NONE);
    assert_eq!((r.no_modal(), d.showing()), (true, None), "closed with its form");
    r.chord("o", M::CONTROL);
    let was = r.modal::<PathPrompt>().text();
    r.answer_dialog_number(2, Picked::Chosen(dir.join("a.sql")));
    assert_eq!(r.modal::<PathPrompt>().text(), was, "it was for the form before");
    r.key(NamedKey::Escape, NONE);

    // Another engine: the field for the file is gone, and comes back empty.
    new_sqlite(&mut r);
    r.chord("o", M::CONTROL);
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(d.showing(), None);
    r.key(NamedKey::ArrowRight, NONE);
    r.answer_dialog_number(3, Picked::Chosen(dir.join("a.sqlite")));
    assert_eq!(field(r.modal::<ConnForm>().dialog(), "File").0, "");

    r.chord("o", M::CONTROL);
    assert!(d.showing().is_some());
    r.quit();
    assert_eq!(d.showing(), None, "and with the app");
}

/// An answer that comes under another form, or a question, fills its field and no more.
#[test]
fn an_answer_under_another_form_waits_there() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    for name in ["there.sql", "chosen.sql"] {
        std::fs::write(dir.join(name), "old").unwrap();
    }
    let d = r.file_dialogs();
    r.type_text("SELECT 1");
    r.chord("s", M::CONTROL);
    r.chord("o", M::CONTROL);
    set_path(&mut r, "there.sql");
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<Confirm>().is_some());
    r.choose_file(&d, dir.join("chosen.sql"));
    assert!(r.top::<Confirm>().is_some(), "the question stays");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.modal::<PathPrompt>().text(), shown(&dir.join("chosen.sql")));
    assert_eq!(std::fs::read_to_string(dir.join("chosen.sql")).unwrap(), "old", "nothing saved yet");
}

/// A system that turns out to have no dialog says so at the field, plainly; the forms opened
/// from then on have no button. A dialog that failed says why, and can be asked for again.
#[test]
fn no_dialog_after_all() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let d = r.file_dialogs();
    r.chord("o", M::CONTROL);
    d.refuse("The system's file dialog could not be started: no such file.");
    r.chord("o", M::CONTROL);
    assert!(r.modal::<PathPrompt>().notes()[0].text.contains("could not be started"));
    r.chord("o", M::CONTROL);
    r.answer_dialog(&d, Picked::Failed("The portal said no.".into()));
    assert_eq!(r.modal::<PathPrompt>().notes()[0].text, "The portal said no.");
    r.chord("o", M::CONTROL);
    r.answer_dialog(&d, Picked::NoDialog);
    assert_eq!(r.modal::<PathPrompt>().notes()[0].text, "This system has no file dialog. Type the path");
    let asked = d.count();
    r.chord("o", M::CONTROL);
    assert_eq!(d.count(), asked, "not asked again");
    r.key(NamedKey::Escape, NONE);
    r.chord("o", M::CONTROL);
    assert_eq!(r.modal::<PathPrompt>().browse_rect(), None);
}

/// Tab in a path's field completes, and goes on to Browse… and the buttons once there is
/// nothing to complete; Shift+Tab goes back. In a connection's file field, which Tab also
/// passes on its way through the form, it completes only what is being typed.
#[test]
fn tab_completes_and_then_goes_on() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let dir = r.dir.path().to_path_buf();
    std::fs::write(dir.join("report.sql"), "").unwrap();
    std::fs::write(dir.join("shop.sqlite"), "").unwrap();
    r.file_dialogs();
    r.chord("o", M::CONTROL);
    r.type_text("rep");
    r.key(NamedKey::Tab, NONE);
    let p = r.modal::<PathPrompt>();
    assert_eq!((p.text(), Buttons::focused_button(p)), (shown(&dir.join("report.sql")), None));
    for button in ["Browse…", "Cancel", "Open"] {
        r.key(NamedKey::Tab, NONE);
        assert_eq!(Buttons::focused_button(r.modal::<PathPrompt>()), Some(button));
    }
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Tab, M::SHIFT);
    assert_eq!(Buttons::focused_button(r.modal::<PathPrompt>()), Some("Open"));
    r.key(NamedKey::Escape, NONE);

    new_sqlite(&mut r);
    while r.modal::<ConnForm>().focused_field() != Some("File") {
        r.key(NamedKey::Tab, NONE);
    }
    r.type_text(&format!("{}/sho", dir.display()));
    r.key(NamedKey::Tab, NONE);
    let f = r.modal::<ConnForm>();
    assert_eq!((field(f.dialog(), "File").0, f.focused_field()), (dir.join("shop.sqlite").display().to_string(), Some("File")));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_button(), Some("Browse…"));
    // Back into the field, whose text is selected: Tab passes it.
    r.modal_mut::<ConnForm>().set_name("x");
    r.key(NamedKey::Tab, M::SHIFT);
    assert_eq!(r.modal::<ConnForm>().focused_field(), Some("File"));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.modal::<ConnForm>().focused_button(), Some("Browse…"));
}

/// Images of each form with Browse…, and of Open with the files used last, for a person to look
/// at: both themes, scale 2, and a window of 480 by 300.
#[test]
#[ignore = "writes images; see the file header of main.rs"]
fn file_picker_snapshots() {
    let small = (480, 300);
    let variants = [
        ("dark", Theme::default(), 1.0, (1280, 800)),
        ("light", Theme::of(LATTE), 1.0, (1280, 800)),
        ("dark-2x", Theme::default(), 2.0, (1280, 800)),
        ("dark-small", Theme::default(), 1.0, small),
        ("light-small", Theme::of(LATTE), 1.0, small),
    ];
    let conns = "[script.fw]\nrun = [\"~/bin/allow-me\", \"--rule\", \"kvero shop\"]\n\n\
        [[connection]]\nid = \"lite\"\nname = \"Lite\"\nengine = \"sqlite\"\ndatabase = \"$DIR/lite.sqlite\"\n\n\
        [[connection]]\nid = \"shop\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db.shop\"\nbefore = \"fw\"\n\n\
        [[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\nendpoint = \"https://127.0.0.1:8443\"\ntls_ca = \"$DIR/ca.pem\"\n";
    for (variant, theme, scale, (w, h)) in variants {
        let Some(mut r) = Rig::builder().connections(conns).theme(theme, scale).window(w, h).start() else { return };
        sqlite_file(r.dir.path(), "lite.sqlite");
        let dir = r.dir.path().to_path_buf();
        std::fs::create_dir(dir.join("queries")).unwrap();
        for n in ["orders.sql", "Umsätze 2026.sql", "errors.kql"] {
            std::fs::write(dir.join("queries").join(n), "SELECT 1").unwrap();
            r.chord("o", M::CONTROL);
            set_path(&mut r, &dir.join("queries").join(n).display().to_string());
            r.key(NamedKey::Enter, NONE);
        }
        let d = r.file_dialogs();
        let s = |r: &mut Rig, name: &str| r.snap(&format!("picker-{name}-{variant}"));
        r.chord("o", M::CONTROL);
        s(&mut r, "open");
        r.key(NamedKey::ArrowDown, NONE);
        r.key(NamedKey::ArrowDown, NONE);
        s(&mut r, "open-lit");
        r.key(NamedKey::ArrowUp, NONE);
        r.key(NamedKey::ArrowUp, NONE);
        r.chord("o", M::CONTROL);
        r.chord("o", M::CONTROL);
        s(&mut r, "open-twice");
        r.answer_dialog(&d, Picked::NoDialog);
        s(&mut r, "open-no-dialog");
        r.key(NamedKey::Escape, NONE);
        let _d = r.file_dialogs();
        r.chord("S", M::CONTROL | M::SHIFT);
        r.key(NamedKey::Tab, NONE);
        r.key(NamedKey::Tab, NONE);
        s(&mut r, "save");
        r.key(NamedKey::Escape, NONE);
        r.run_to_end("SELECT 1 AS id, 'Zürich' AS city");
        r.chord("e", M::CONTROL);
        s(&mut r, "export");
        r.key(NamedKey::Escape, NONE);
        // The sidebar, which opens the connection form, has no room in the small window.
        let small = (w, h) == small;
        if small {
            r.resize(1280, 800);
        }
        let s = |r: &mut Rig, name: &str| {
            if small {
                // Away and back, which brings the button into the small window's view.
                r.resize(w, h);
                r.key(NamedKey::Tab, M::SHIFT);
                r.key(NamedKey::Tab, NONE);
            }
            s(r, name);
            if small {
                r.resize(1280, 800);
            }
        };
        edit(&mut r, "lite");
        r.tab_to::<ConnForm>("Browse…");
        s(&mut r, "sqlite");
        r.key(NamedKey::Escape, NONE);
        edit(&mut r, "logs");
        r.tab_to::<ConnForm>("Browse…");
        s(&mut r, "ca");
        r.key(NamedKey::Escape, NONE);
        edit(&mut r, "shop");
        open_from_form(&mut r, "SSH profile…");
        r.tab_to::<SshForm>("Browse…");
        s(&mut r, "ssh");
        r.key(NamedKey::Escape, NONE);
        open_from_form(&mut r, "Script…");
        r.tab_to::<ScriptForm>("Browse…");
        s(&mut r, "script");
    }
}
