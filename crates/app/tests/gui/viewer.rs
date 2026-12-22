//! The cell viewer with values of megabytes: shown whole up to the size `settings.toml` gives,
//! pretty-printed, a long line cut to that size, and copied as they are. Over a megabyte a value
//! is made ready on the viewer's thread, and the pane says so meanwhile. SQL Server's plan XML
//! shows as its plan, with a switch to the XML.

use super::*;
use kvero::viewer::Format;

/// Three rows of one column: a JSON array of 40,000 objects (1.4 MB, on one line), 3 MB of
/// zeros, and a short text.
const BIG_SQL: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40000) \
SELECT json_group_array(json_object('id', i, 'name', 'customer ' || i)) AS v FROM n \
UNION ALL SELECT hex(zeroblob(1572864)) UNION ALL SELECT 'short';";

fn big(r: &mut Rig) {
    sqlite_file(r.dir.path(), "k.sqlite");
    r.run_to_end(BIG_SQL);
    r.focus(Focus::Results);
    r.key(NamedKey::F3, NONE);
}

fn rig() -> Option<Rig> {
    let settings = Settings { cell_viewer_mb: 2, ..Settings::default() };
    Rig::builder().settings(settings).connections(&sqlite_conn("k", "Big", "k.sqlite", "")).start()
}

/// Up to `cell_viewer_mb` a value shows whole, here a JSON document of 1.4 MB pretty-printed,
/// and Ctrl+C in the viewer copies it as the server sent it; past it, the start shows with a
/// note.
#[test]
fn values_show_whole_up_to_the_setting() {
    let Some(mut r) = rig() else { return };
    big(&mut r);
    r.viewer_ready();
    let s = r.viewer().shown().expect("a cell shows");
    assert_eq!((s.format(), s.cut.as_deref()), (Format::Json, None), "{}", s.sizes);
    assert!(s.text.starts_with("[\n  {\n    \"id\": 1,\n    \"name\": \"customer 1\"\n  },\n  {\n"), "{}", &s.text[..80]);
    assert!(s.text.ends_with("\"id\": 40000,\n    \"name\": \"customer 40000\"\n  }\n]"));
    let value = s.full.clone().expect("the value, for Ctrl+C");
    assert!(value.len() > 1_400_000 && !value.contains('\n'), "{} bytes", value.len());
    let v = r.layout().viewer;
    r.click(v.x + 30, v.y + 60, MouseButton::Left);
    assert_eq!(r.focused(), Focus::Viewer);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(value.as_str()), "the value as sent");

    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.viewer_ready();
    let s = r.viewer().shown().expect("a cell shows");
    assert_eq!((s.cut.as_deref(), s.text.len()), (Some("Showing the first 2.0 MB of 3.0 MB"), 2 * 1024 * 1024));

    // More of it once the settings say so, without going to another cell and back.
    r.chord(",", M::CONTROL);
    r.modal_mut::<kvero::settings_form::SettingsForm>().set("Cell viewer limit (MB)", "4");
    r.key(NamedKey::Enter, M::CONTROL);
    r.viewer_ready();
    let s = r.viewer().shown().expect("the cell still shows");
    assert_eq!((s.cut.as_deref(), s.text.len()), (None, 3 * 1024 * 1024));
}

/// A value over a megabyte is made ready on the viewer's thread: until the window wakes to take
/// it, the pane shows its column and size and says it is being prepared, and there is nothing
/// to copy. Moving on drops it: a small value shows at once and stays, whatever comes back for
/// the large ones passed over.
#[test]
fn large_values_are_prepared_off_the_window_thread() {
    let Some(mut r) = rig() else { return };
    big(&mut r);
    let s = r.viewer().shown().expect("a cell shows");
    assert_eq!((s.format(), s.cut.as_deref(), s.sizes.as_str(), s.name.as_str()), (Format::Pending, Some("Preparing 1.4 MB…"), "1.4 MB", "v"));
    assert!(r.viewer().waiting());
    assert!(r.wake_deadline().is_some_and(|d| d <= Instant::now() + Duration::from_millis(30)), "the window looks soon");
    r.host.clipboard = None;
    let v = r.layout().viewer;
    r.click(v.x + 30, v.y + 60, MouseButton::Left);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard, None, "nothing to copy yet");
    r.key(NamedKey::Escape, NONE);

    // Down past the 3 MB value to the short one: it shows at once.
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.viewer().shown().map(|s| s.format()), Some(Format::Pending));
    r.key(NamedKey::ArrowDown, NONE);
    assert!(!r.viewer().waiting());
    assert_eq!(r.viewer().shown().map(|s| s.text.as_str()), Some("short"));
    // What the thread made of the values passed over is dropped as it comes.
    std::thread::sleep(Duration::from_millis(300));
    let now = r.now();
    r.wake(now);
    assert_eq!(r.viewer().shown().map(|s| s.text.as_str()), Some("short"));

    // Back up: the 3 MB value is made ready again and comes in.
    r.key(NamedKey::ArrowUp, NONE);
    assert!(r.viewer().waiting());
    r.viewer_ready();
    assert_eq!(r.viewer().shown().map(|s| (s.format(), s.text.len())), Some((Format::Plain, 2 * 1024 * 1024)));
}

/// Two plans of SQL Server as a SQLite text, so no server is needed: a seek with a key lookup,
/// and a scan an index would have spared.
fn plans_sql() -> String {
    let quoted = |xml: &str| xml.replace('\'', "''");
    format!(
        "SELECT 1 AS plan_id, '{}' AS query_plan UNION ALL SELECT 2, '{}';",
        quoted(include_str!("../../../core/src/showplan/fixtures/seek_and_lookup.xml")),
        quoted(include_str!("../../../core/src/showplan/fixtures/missing_index.xml")),
    )
}

/// SQL Server's plan XML shows as its plan, a tree of its steps. The pane's switch shows the XML
/// instead, and so the next plan too, until it is switched back; Ctrl+C copies the XML either
/// way, as the server sent it.
#[test]
fn a_plan_shows_as_its_steps_and_switches_to_its_xml() {
    let Some(mut r) = rig() else { return };
    sqlite_file(r.dir.path(), "k.sqlite");
    r.run_to_end(&plans_sql());
    r.focus(Focus::Results);
    r.key(NamedKey::F3, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    let s = r.viewer().shown().expect("a cell shows").clone();
    assert_eq!((s.format(), s.kind, s.switch), (Format::Plan, Some("PLAN"), Some("Show XML")));
    assert!(s.text.contains("├ Index Seek  50% · 1 row\n│   dbo.orders.ix_customer AS o\n"), "{}", s.text);
    assert!(s.full.as_deref().is_some_and(|x| x.starts_with("<ShowPlanXML")), "the XML, for Ctrl+C");

    let v = r.layout().viewer;
    r.click(v.x + 30, v.y + v.h / 2, MouseButton::Left);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), s.full.as_deref(), "the XML as sent");

    let switch = r.viewer().switch_button();
    assert!(switch.w > 0, "the switch is drawn");
    r.click(switch.x + switch.w / 2, switch.y + switch.h / 2, MouseButton::Left);
    let s = r.viewer().shown().expect("a cell shows");
    assert_eq!((s.format(), s.switch), (Format::Xml, Some("Show plan")));
    assert!(s.text.starts_with("<ShowPlanXML xmlns=\"http://schemas.microsoft.com/sqlserver/2004/07/showplan\""), "{}", &s.text[..80]);

    // The next plan shows as XML too.
    r.focus(Focus::Results);
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(r.viewer().shown().map(|s| s.format()), Some(Format::Xml));
    let switch = r.viewer().switch_button();
    r.click(switch.x + switch.w / 2, switch.y + switch.h / 2, MouseButton::Left);
    let s = r.viewer().shown().expect("a cell shows");
    assert_eq!(s.format(), Format::Plan);
    assert!(s.text.contains("⚠ Missing index, would cut the cost by 99.9 %: dbo.orders (amount)\n"), "{}", s.text);

    // A value that is no plan has no switch.
    r.focus(Focus::Results);
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(r.viewer().shown().and_then(|s| s.switch), None);
    assert_eq!(r.viewer().switch_button().w, 0);
}
