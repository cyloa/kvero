//! Export: the loaded rows or the full result into a file, cancelled, and the full result offered
//! only where it reads what the grid shows.

use super::*;

/// Ctrl+E: the loaded rows as shown (sorted) to CSV with a semicolon, and without a BOM, as the
/// "For Excel" box starts off; the full result streamed by a re-run to JSON lines; replacing
/// asks; a running export cancels and its file goes.
#[test]
fn export_loaded_full_and_cancel() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    let d = r.dir.path().to_path_buf();
    r.run_to_end("SELECT 3 AS n, 'c;d' AS s UNION ALL SELECT 1, 'a' UNION ALL SELECT 2, 'b\"q'");
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert_eq!(f.path_text(), format!("{}/result.csv", kvero::files::display(&d)));
    assert!(!f.full(), "a complete result exports its loaded rows by default");
    f.set_delimiter(';');
    f.set_path_text("sorted");
    let csv = f.export_format();
    assert!(matches!(&csv, kvero_core::export::RowFormat::Csv(o) if !o.bom && !o.guards_formulas()), "{csv:?}");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    wait_export(&mut r);
    assert!(r.notice().unwrap().starts_with("Exported 3 rows to"), "{:?}", r.notice());
    // No byte order mark before the header.
    assert_eq!(std::fs::read_to_string(d.join("sorted.csv")).unwrap(), "n;s\r\n1;a\r\n2;\"b\"\"q\"\r\n3;\"c;d\"\r\n");

    // The full result of a paused query, streamed to JSON lines by a run of its own.
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    let loaded = r.tab().results()[0].set.rows();
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert!(f.full(), "a paused result exports in full by default");
    f.set_format(kvero::export::Format::JsonLines);
    f.set_path_text("all");
    r.key(NamedKey::Enter, NONE);
    assert!(r.export_running());
    wait_export(&mut r);
    let text = std::fs::read_to_string(d.join("all.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 5000, "{:?}", r.notice());
    assert_eq!(text.lines().last(), Some("{\"x\":5000}"));
    assert_eq!(r.tab().results()[0].set.rows(), loaded, "the grid's result did not grow");
    assert_eq!(r.tab().session_state(), TabState::Paused, "and is still paused");

    // Replacing asks.
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    f.set_format(kvero::export::Format::JsonLines);
    f.set_path_text("all.jsonl");
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::ExportOverwrite(_))));
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal() && !r.export_running());

    // A full result that never ends: cancelled with Esc (no query runs in the tab), the file goes.
    // The tab's own run of it stops at its first page and is cancelled first.
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x, 'some text ' || x FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    r.key(NamedKey::Escape, NONE);
    r.pump_until("the cancel", |a| !a.tabs()[0].busy());
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    f.set_full(true);
    f.set_path_text("endless.tsv");
    f.set_format(kvero::export::Format::Tsv);
    r.key(NamedKey::Enter, NONE);
    wait_exported(&mut r, 3000);
    assert!(r.status().iter().any(|s| s.starts_with("exporting to endless.tsv: ")), "{:?}", r.status());
    let part = r.export_job().unwrap().part.clone();
    assert_eq!(kvero_core::export::part_files(&d.join("endless.tsv")), vec![part.clone()]);
    assert!(part.exists() && !d.join("endless.tsv").exists(), "the rows go to a temporary file until the export is complete");
    // Ctrl+E while it runs asks whether to cancel it, starting on the button that keeps it.
    r.chord("e", M::CONTROL);
    assert_eq!(r.confirm_dialog().focused_button(), Some("Keep exporting"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal() && r.export_running(), "Enter keeps the export");
    r.focus(Focus::Editor);
    r.key(NamedKey::Escape, NONE);
    wait_export(&mut r);
    assert!(r.notice().unwrap().starts_with("Export cancelled"), "{:?}", r.notice());
    assert!(!d.join("endless.tsv").exists() && !part.exists(), "the partial file was removed");

    // Replacing a file: a cancelled export leaves it as it was.
    std::fs::write(d.join("keep.tsv"), "the old export\n").unwrap();
    r.chord("e", M::CONTROL);
    if let Some(f) = r.top_mut::<ExportForm>() {
        f.set_full(true);
        f.set_path_text("keep.tsv");
        f.set_format(kvero::export::Format::Tsv);
    }
    r.key(NamedKey::Enter, NONE);
    r.confirm_with("Replace");
    wait_exported(&mut r, 1000);
    // The window closes during the export: it stops, and the old file stays. The engine removes
    // the unfinished file as the cancel reaches it (and the window waits for the engine to stop).
    r.quit();
    assert!(!r.export_running());
    let deadline = Instant::now() + T;
    while !kvero_core::export::part_files(&d.join("keep.tsv")).is_empty() {
        assert!(Instant::now() < deadline, "the unfinished file stays");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(std::fs::read_to_string(d.join("keep.tsv")).unwrap(), "the old export\n");
}

/// M3: the full export goes to the database the tab's session works in after `USE`; with a
/// transaction open in the tab it is not offered.
#[test]
fn full_export_follows_the_session() {
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"tenant_a\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: None,
        database: Some("tenant_b".into()),
        schema: None,
        tls: false,
        legacy_tls: false,
        signed_in: None,
    };
    r.tab_event(tab, TabEvent::Connected(info));
    r.editor_mut(0).set_text("SELECT * FROM orders");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.last_run(tab).one_row(&mut r, false);
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert!(f.full() && f.message().contains("tenant_b"), "{}", f.message());
    r.key(NamedKey::Enter, NONE);
    let exports = commands(&rec, "Export");
    assert!(exports.last().unwrap().contains("Full { connection: \"ms\", sql: \"USE tenant_b;\\nSELECT * FROM orders\", range: None }"), "{exports:?}");
    // The engine runs it on a session of its own (its first result set, see the engine's tests)
    // and says how it ended.
    let export = r.export_job().unwrap().export;
    r.event(Event::ExportProgress { export, rows: 1 });
    assert!(r.status().iter().any(|s| s.contains(": 1 rows")), "{:?}", r.status());
    r.event(Event::ExportDone { export, end: JobEnd::Done(1) });
    assert!(!r.export_running());
    assert!(r.notice().unwrap().starts_with("Exported 1 row"), "{:?}", r.notice());

    r.tab_event(tab, TabEvent::Transaction(kvero_engine::TxState::Open));
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert!(!f.full_offered() && f.message().contains("transaction is open"), "{}", f.message());
}

/// B58: the export dialog counts the rows the grid shows: with the view filtered to one of
/// three rows, the loaded rows it offers are that one.
#[test]
fn the_export_dialog_counts_the_rows_shown() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "f.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "f.sqlite");
    r.run_to_end("SELECT 'apple' AS fruit UNION ALL SELECT 'pear' UNION ALL SELECT 'plum'");
    r.focus(Focus::Results);
    r.type_text("pe");
    assert_eq!(r.tab().current_result().unwrap().shown_rows(), 1);
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert_eq!(f.loaded_label(), "The 1 row loaded, as sorted and filtered");
}

/// S25: the dialog's title names the result as its sub-tab does ("orders"), and "NULL as" changes how a
/// CSV file writes NULL; left alone, CSV keeps its empty field and TSV its `NULL`. Text that is
/// the NULL text is quoted in CSV, so the two stay apart.
#[test]
fn export_null_as_and_the_results_name() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "n.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "n.sqlite");
    let d = r.dir.path().to_path_buf();
    r.run_to_end("WITH orders(id, note) AS (VALUES (1, NULL), (2, ''), (3, 'NULL'), (4, '\\N')) SELECT id, note FROM orders");
    let export = |r: &mut Rig, path: &str, choose: &dyn Fn(&mut ExportForm)| {
        r.chord("e", M::CONTROL);
        let f = r.modal_mut::<ExportForm>();
        f.set_path_text(path);
        choose(f);
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal(), "{:?}", r.notice());
        wait_export(r);
        std::fs::read_to_string(d.join(path)).unwrap()
    };

    r.chord("e", M::CONTROL);
    assert_eq!(r.modal::<ExportForm>().title(), "Export orders");
    assert_eq!(r.modal::<ExportForm>().null_text(), "", "CSV starts with NULL as an empty field");
    r.key(NamedKey::Escape, NONE);

    let plain = export(&mut r, "plain.csv", &|_| {});
    assert_eq!(plain, "id,note\r\n1,\r\n2,\"\"\r\n3,NULL\r\n4,\\N\r\n");
    let nulls = export(&mut r, "nulls.csv", &|f| f.set_null("NULL"));
    assert_eq!(nulls, "id,note\r\n1,NULL\r\n2,\"\"\r\n3,\"NULL\"\r\n4,\\N\r\n");
    let mysql = export(&mut r, "mysql.csv", &|f| f.set_null("\\N"));
    assert_eq!(mysql, "id,note\r\n1,\\N\r\n2,\"\"\r\n3,NULL\r\n4,\"\\N\"\r\n");
    let tsv = export(&mut r, "plain.tsv", &|f| f.set_format(kvero::export::Format::Tsv));
    assert_eq!(tsv, "id\tnote\n1\tNULL\n2\t\n3\tNULL\n4\t\\\\N\n", "TSV keeps its NULL");
    let tsv = export(&mut r, "mysql.tsv", &|f| {
        f.set_format(kvero::export::Format::Tsv);
        f.set_null("\\N");
    });
    assert_eq!(tsv, "id\tnote\n1\t\\N\n2\t\n3\tNULL\n4\t\\\\N\n");

    // A result that reads no table has no name of its own ("Result 1" only counts): the title
    // stays as it was.
    r.run_to_end("SELECT 1 AS n");
    r.chord("e", M::CONTROL);
    assert_eq!(r.modal::<ExportForm>().title(), "Export the result");
}

/// The dialog starts from the choices of the last export: the format (and the file's
/// extension), the delimiter, the column names, the mark for Excel, and how each format writes
/// NULL, which is the format's own. A dialog closed without exporting changes nothing. The
/// session keeps them for the app's next run. They were reset each time it opened.
#[test]
fn the_export_dialog_remembers_its_choices() {
    use kvero::export::{ExportChoices, Format};
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "n.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "n.sqlite");
    let d = r.dir.path().to_path_buf();
    let query = "WITH orders(id, note) AS (VALUES (1, NULL), (2, 'x')) SELECT id, note FROM orders";
    r.run_to_end(query);
    let exported = |r: &mut Rig, path: &str| {
        r.modal_mut::<ExportForm>().set_path_text(path);
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal(), "{:?}", r.notice());
        wait_export(r);
        std::fs::read_to_string(d.join(path)).unwrap()
    };

    // Closed without exporting: the next dialog starts as this one did.
    r.chord("e", M::CONTROL);
    assert_eq!(r.modal::<ExportForm>().choices(), ExportChoices::default());
    let f = r.modal_mut::<ExportForm>();
    f.set_format(Format::Tsv);
    f.set_null("\\N");
    r.key(NamedKey::Escape, NONE);
    r.chord("e", M::CONTROL);
    assert_eq!(r.modal::<ExportForm>().choices(), ExportChoices::default(), "closing without exporting keeps nothing");

    // TSV without the column names, NULL as \N.
    let f = r.modal_mut::<ExportForm>();
    f.set_format(Format::Tsv);
    f.set_null("\\N");
    f.set_header(false);
    assert_eq!(exported(&mut r, "a.tsv"), "1\t\\N\n2\tx\n");

    // The next dialog is TSV's, its path too; CSV still writes NULL its own way.
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert!(f.path_text().ends_with("/orders.tsv"), "{}", f.path_text());
    assert_eq!(f.null_text(), "\\N");
    f.set_format(Format::Csv);
    assert_eq!(f.null_text(), "", "CSV's own");
    f.set_delimiter(';');
    f.set_null("NULL");
    assert_eq!(exported(&mut r, "b.csv"), "1;NULL\r\n2;x\r\n");
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert_eq!(f.null_text(), "NULL");
    f.set_format(Format::Tsv);
    assert_eq!(f.null_text(), "\\N", "TSV's own");
    r.key(NamedKey::Escape, NONE);
    let last = ExportChoices { format: Format::Csv, delimiter: ';', header: false, bom: false, csv_null: "NULL", tsv_null: "\\N" };
    r.save_session();
    assert_eq!(r.session().export, Some(last.clone()));

    // The app's next run.
    let dir = r.dir.clone();
    drop(r);
    let Some(mut r) = Rig::builder().folder(dir).start() else { return };
    r.run_to_end(query);
    r.chord("e", M::CONTROL);
    assert_eq!(r.modal::<ExportForm>().choices(), last);
    assert_eq!(exported(&mut r, "c.csv"), "1;NULL\r\n2;x\r\n");
}
