//! The settings (Ctrl+,): the form over `settings.toml` starts from the file, says what is wrong
//! in it, writes only what was changed, and what it changes goes by at once. A file that cannot
//! be read is left alone.

use kvero::settings_form::SettingsForm;
use kvero_platform::picker::{Answer as Picked, Purpose};
use kvero_ui::theme::LATTE;

use super::*;

const FONT: &str = "Interface size (pt)";
const GRID: &str = "Grid size (pt)";
const PAGE: &str = "Rows per page";
const KEEPALIVE: &str = "SSH keepalive (s, 0 = off)";
const MONO: &str = "Editor font";
const MEMORY: &str = "Memory limit per result (MB)";
const CLI: &str = "Azure CLI";
const AZURE: &str = "Show the Azure view";

fn open(r: &mut Rig) {
    r.chord(",", M::CONTROL);
    assert!(r.top::<SettingsForm>().is_some(), "Ctrl+, opens the settings: {:?}", r.notice());
}

/// Types `text` into the field `label`.
fn set(r: &mut Rig, label: &str, text: &str) {
    assert!(r.modal::<SettingsForm>().told(label).is_some(), "no field {label}");
    r.modal_mut::<SettingsForm>().set(label, text);
}

/// What the field `label` holds.
fn holds(r: &Rig, label: &str) -> String {
    r.modal::<SettingsForm>().told(label).unwrap_or_else(|| panic!("no field {label}")).0
}

/// What stands under the field `label`.
fn under(r: &Rig, label: &str) -> String {
    r.modal::<SettingsForm>().told(label).and_then(|(_, m)| m.map(str::to_string)).unwrap_or_default()
}

fn save(r: &mut Rig) {
    r.key(NamedKey::Enter, M::CONTROL);
}

fn written(r: &Rig) -> String {
    std::fs::read_to_string(settings_path(r.dir.path())).unwrap_or_default()
}

fn write(r: &Rig, text: &str) {
    std::fs::write(settings_path(r.dir.path()), text).unwrap();
}

/// The settings the engine was told last.
fn engine_has(r: &Rig) -> Settings {
    let sent = r.rec.0.lock().unwrap();
    let last = sent.iter().rev().find_map(|c| if let Command::SetConfig { settings, .. } = c { Some(settings.clone()) } else { None });
    last.expect("a SetConfig was sent")
}

fn rig() -> Option<Rig> {
    Rig::builder().connections(&sqlite("a", "Orders")).scripted()
}

/// Without a file the form shows the defaults. What is changed goes into a new file, alone, and
/// the engine and the window go by it at once.
#[test]
fn a_change_is_written_and_goes_by_at_once() {
    let Some(mut r) = rig() else { return };
    r.focus(Focus::Editor);
    open(&mut r);
    assert_eq!((holds(&r, FONT).as_str(), holds(&r, PAGE).as_str()), ("9.75", "1000"));
    let before = r.text().px();
    set(&mut r, FONT, "14");
    set(&mut r, PAGE, "250");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_eq!(written(&r), "[font]\nui_size = 14\n\n[results]\nrow_page = 250\n");
    assert_eq!(engine_has(&r), Settings { ui_size: 14.0, row_page: 250, ..Settings::default() });
    assert!(r.text().px() > before, "the text grew");
    assert_eq!(r.notice(), Some("Settings saved"));
    assert_eq!(r.focused(), Focus::Editor);
    // It opens on what was saved.
    open(&mut r);
    assert_eq!((holds(&r, FONT).as_str(), holds(&r, PAGE).as_str()), ("14", "250"));
}

/// Cancel and Esc change nothing: no file, and nothing for the engine.
#[test]
fn cancel_changes_nothing() {
    let Some(mut r) = rig() else { return };
    let sent = r.rec.0.lock().unwrap().len();
    open(&mut r);
    set(&mut r, PAGE, "250");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    open(&mut r);
    assert_eq!(holds(&r, PAGE), "1000");
    set(&mut r, PAGE, "250");
    r.tab_to::<SettingsForm>("Cancel");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal() && !settings_path(r.dir.path()).exists());
    assert_eq!(r.rec.0.lock().unwrap().len(), sent);
}

/// A file edited by hand keeps its comments and what Kvero does not know, also what was changed
/// while the form was open; a setting put back to its default is no longer needed in it, but
/// stays where the user wrote it.
#[test]
fn the_file_stays_the_users() {
    let Some(mut r) = rig() else { return };
    write(&r, "# mine\n[results]\nrow_page = 500 # enough\nfoo = 1\n");
    open(&mut r);
    assert_eq!(holds(&r, PAGE), "500", "read as it opens");
    write(&r, "# mine\n[results]\nrow_page = 500 # enough\nfoo = 1\nmemory_budget_mb = 64\n");
    set(&mut r, KEEPALIVE, "");
    set(&mut r, PAGE, "600");
    save(&mut r);
    assert_eq!(written(&r), "# mine\n[results]\nrow_page = 600 # enough\nfoo = 1\nmemory_budget_mb = 64\n");
    let has = engine_has(&r);
    assert_eq!((has.row_page, has.memory_budget_mb), (600, 64), "the change by hand goes by too");
    let m = r.messages(r.tab_id());
    assert!(m.iter().any(|l| l.starts_with("settings.toml: ") && l.contains("foo")), "what is unknown in it is said: {m:?}");
}

/// A value that will not do is refused with why under its field, which gets the keyboard; typing
/// there takes the message away.
#[test]
fn a_wrong_value_is_refused_at_its_field() {
    let Some(mut r) = rig() else { return };
    open(&mut r);
    set(&mut r, GRID, "100");
    set(&mut r, PAGE, "2.5");
    save(&mut r);
    assert_eq!(under(&r, GRID), "must be between 6 and 72");
    assert_eq!(under(&r, PAGE), "must be a whole number between 10 and 1000000");
    assert!(!settings_path(r.dir.path()).exists());
    r.type_text("10");
    assert_eq!((holds(&r, GRID).as_str(), under(&r, GRID).as_str()), ("10", ""), "the first of them had the keyboard, its text selected");
    set(&mut r, PAGE, "20");
    save(&mut r);
    assert!(r.no_modal());
    assert_eq!((engine_has(&r).grid_size, engine_has(&r).row_page), (10.0, 20));
}

/// What the file has wrong stands under its field, with the value used in its place in it;
/// saving writes that one.
#[test]
fn what_is_wrong_in_the_file_shows_at_its_field() {
    let Some(mut r) = rig() else { return };
    write(&r, "[results]\nrow_page = \"many\"\n");
    open(&mut r);
    assert_eq!(holds(&r, PAGE), "1000");
    assert!(under(&r, PAGE).starts_with("settings.toml: "), "{}", under(&r, PAGE));
    save(&mut r);
    assert!(r.no_modal());
    assert!(!written(&r).contains("many"), "{}", written(&r));
}

/// A file that cannot be read is not written over: the form does not open, or, broken since it
/// opened, stays open and says why.
#[test]
fn a_broken_file_is_left_alone() {
    let Some(mut r) = rig() else { return };
    const BROKEN: &str = "[results\nrow_page = 500\n";
    write(&r, BROKEN);
    r.chord(",", M::CONTROL);
    assert!(r.no_modal());
    let said = r.notice().unwrap_or_default().to_string();
    assert!(said.starts_with("settings.toml cannot be read: line 1") && said.ends_with("; fix it there, then open the settings again"), "{said}");
    std::fs::remove_file(settings_path(r.dir.path())).unwrap();
    open(&mut r);
    set(&mut r, PAGE, "250");
    write(&r, BROKEN);
    save(&mut r);
    let form = r.modal::<SettingsForm>();
    assert!(form.dialog().message.starts_with("settings.toml was not saved: line 1"), "{}", form.dialog().message);
    assert_eq!((written(&r).as_str(), holds(&r, PAGE).as_str()), (BROKEN, "250"));
}

/// Defaults fills the form with what Kvero has without a file; only Save makes it so.
#[test]
fn defaults_fill_the_form() {
    let Some(mut r) = rig() else { return };
    write(&r, "[results]\nrow_page = 500\n\n[azure]\nview = false\ncli = \"~/bin/az\"\n");
    open(&mut r);
    assert_eq!(holds(&r, CLI), "~/bin/az");
    r.tab_to::<SettingsForm>("Restore defaults");
    r.key(NamedKey::Enter, NONE);
    assert_eq!((holds(&r, PAGE).as_str(), holds(&r, CLI).as_str()), ("1000", ""));
    assert!(written(&r).contains("row_page = 500"));
    save(&mut r);
    assert_eq!(engine_has(&r), Settings::default());
    assert!(!written(&r).contains("cli"), "{}", written(&r));
}

/// Hiding the Azure view takes the bar away and puts the connections in the view's place; both
/// come back with it.
#[test]
fn the_azure_view_goes_and_comes_back() {
    let Some(mut r) = rig() else { return };
    r.chord("M", M::CONTROL | M::SHIFT);
    assert_eq!(r.sidebar().view(), kvero::sidebar::View::Azure);
    open(&mut r);
    set(&mut r, AZURE, "off");
    save(&mut r);
    assert_eq!(r.sidebar().view(), kvero::sidebar::View::Connections);
    assert_eq!((r.layout().activity.w, r.layout().sidebar.x), (0, 0));
    assert!(r.sidebar().rows.contains(&Row::Conn { id: "a".into(), grouped: false }));
    // The settings still have their key.
    open(&mut r);
    set(&mut r, AZURE, "on");
    save(&mut r);
    assert!(r.layout().activity.w > 0);
}

/// Another font is used at once, and the notice says which one it is where the system has none of
/// that name; what only the next start reads is said to need one. The font keys' steps end with a
/// size that was set.
#[test]
fn fonts_change_at_once_and_the_rest_says_when() {
    let Some(mut r) = rig() else { return };
    r.chord("=", M::CONTROL);
    open(&mut r);
    set(&mut r, MONO, "monospace");
    set(&mut r, KEEPALIVE, "60");
    set(&mut r, GRID, "11");
    save(&mut r);
    let said = r.notice().unwrap_or_default().to_string();
    assert!(said.starts_with("Settings saved. Using ") && said.contains(" for \"monospace\". "), "{said}");
    assert!(said.ends_with(". Restart Kvero to apply the SSH keepalive setting"), "{said}");
    r.chord("0", M::CONTROL);
    assert_eq!(r.notice(), Some("Font size 9.75 pt"));
    r.run_all("SELECT 1 AS one");
    r.draw();
    // The font's own name needs no word about it.
    let used = r.text().family(kvero_ui::text::Face::Mono).to_string();
    open(&mut r);
    set(&mut r, MONO, &used);
    save(&mut r);
    assert_eq!(r.notice(), Some("Settings saved"));
}

/// Only what Kvero does not run with yet waits for a restart: put back, nothing does. What is
/// wrong in the file does not take the notice's place.
#[test]
fn a_restart_is_asked_for_while_one_is_needed() {
    let Some(mut r) = rig() else { return };
    let save_keepalive = |r: &mut Rig, seconds: &str| {
        open(r);
        set(r, KEEPALIVE, seconds);
        save(r);
        r.notice().unwrap_or_default().to_string()
    };
    assert_eq!(save_keepalive(&mut r, "60"), "Settings saved. Restart Kvero to apply the SSH keepalive setting");
    assert_eq!(save_keepalive(&mut r, "30"), "Settings saved");
    write(&r, "[ssh]\nkeepalive_seconds = 30\nfoo = 1\n");
    assert_eq!(save_keepalive(&mut r, "90"), "Settings saved. Restart Kvero to apply the SSH keepalive setting. settings.toml has problems, see Messages");
    let m = r.messages(r.tab_id());
    assert!(m.iter().any(|l| l.starts_with("settings.toml: ") && l.contains("foo")), "{m:?}");
}

/// The engine goes by new limits from the next run on. The run that is paused keeps those it
/// started with, and the question whether to load the rest names them.
#[test]
fn limits_hold_from_the_next_run() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    // Rows come in blocks of 512, and a page ends with the block that fills it.
    assert_eq!(r.tab().results()[0].set.rows(), 1024);
    open(&mut r);
    set(&mut r, PAGE, "50");
    set(&mut r, MEMORY, "16");
    save(&mut r);
    assert!(r.no_modal(), "{:?}", r.notice());
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    let asked = r.confirm_dialog().body.plain();
    assert!(asked.contains("memory budget of 256 MB"), "{asked}");
    r.key(NamedKey::Escape, NONE);
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page of the next run", |a| a.tabs()[0].session_state() == TabState::Paused && a.tabs()[0].results()[0].set.rows() == 512);
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    let asked = r.confirm_dialog().body.plain();
    assert!(asked.contains("memory budget of 16 MB"), "{asked}");
}

/// The Azure CLI has Browse… as every field that takes a file, by a click and with Ctrl+O.
#[test]
fn the_azure_cli_is_chosen_in_the_file_dialog() {
    let Some(mut r) = rig() else { return };
    let d = r.file_dialogs();
    let program = r.dir.path().join("az");
    std::fs::write(&program, "").unwrap();
    open(&mut r);
    r.click_browse::<SettingsForm>();
    assert_eq!((d.last().purpose, d.last().title.as_str()), (Purpose::Open, "Choose the Azure CLI"));
    r.answer_dialog(&d, Picked::Cancelled);
    assert_eq!(holds(&r, CLI), "");
    r.chord("o", M::CONTROL);
    r.choose_file(&d, &program);
    assert_eq!(holds(&r, CLI), kvero::files::display(&program));
    save(&mut r);
    assert_eq!(engine_has(&r).azure_cli, Some(kvero::files::display(&program)));
}

/// The form, for a person to look at.
#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn settings_snapshots() {
    let sizes = [("dark", Theme::default(), 1.0, 1280, 800), ("light", Theme::of(LATTE), 1.0, 1280, 1000), ("dark-2x", Theme::default(), 2.0, 1280, 800)];
    for (variant, theme, scale, w, h) in sizes.into_iter().chain([("small", Theme::default(), 1.0, 480, 300)]) {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).theme(theme, scale).window(w, h).scripted() else { return };
        let _dialogs = r.file_dialogs();
        write(&r, "[results]\nmemory_budget_mb = 5\n");
        open(&mut r);
        r.snap(&format!("settings-0-form-{variant}"));
        set(&mut r, GRID, "100");
        save(&mut r);
        r.snap(&format!("settings-1-refused-{variant}"));
    }
}
