//! A running query keeps the result of the run before on screen, dimmed under its band, until
//! its own first result set arrives or it ends without one (S20); and nothing acts on that
//! stale result: not export, a pin, the cell viewer, copy, a sort or a filter. What was opened
//! on a result (the export dialog, the chart setup, the questions for a reference line or for
//! loading the rest, the path of a chart's picture) acts on that result or on none, never on
//! the one that took its place.

use super::*;
use kvero::results::chart::setup::SetupHit;
use kvero::results::stale_note;
use kvero::results::strip::StripHit;
use kvero_core::result::ChunkBuilder;
use kvero_ui::canvas::blend;

/// A scripted rig on SQLite whose tab ran `SELECT a FROM t` and shows its three rows; `None`
/// when no font is installed.
fn rig_with_a_result() -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    let tab = r.tab_id();
    r.run_all("SELECT a FROM t");
    let run = r.start(tab);
    run.select(&mut r, "a", &[1, 2, 3]);
    run.done(&mut r);
    assert_eq!(r.tab().view(), View::Result(0));
    Some(r)
}

/// Clicks the sub-tab that shows `view`.
fn click_sub_tab(r: &mut Rig, view: View) {
    let strip = r.layout().result_tabs;
    let y = strip.y + strip.h / 2;
    let x =
        (strip.x..strip.right()).find(|&x| r.tab().result_tabs().hit(x as f64, y as f64) == Some(view)).unwrap_or_else(|| panic!("no sub-tab for {view:?}"));
    r.click(x + 2, y, MouseButton::Left);
}

/// The grid does not blank as the next run starts: the result before stays where it was, under
/// the running band, each pixel of it under 55% of the background, and its sub-tab stays to come
/// back to from the messages. The run's first result set takes its place.
#[test]
fn a_run_keeps_the_last_result_dimmed_under_its_band() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    let (before, grid0) = (r.buf.clone(), r.layout().grid);
    assert!(r.layout().band.is_empty());

    r.run_all("SELECT b FROM u");
    let run = r.start(tab);
    assert_eq!(r.tab().view(), View::Stale);
    assert!(r.tab().results().is_empty(), "kept apart from the tab's results");
    let (band, grid) = (r.layout().band, r.layout().grid);
    assert!(!band.is_empty() && band.bottom() == grid.y, "the running band over the kept grid: {band:?} {grid:?}");
    assert_eq!((grid.x, grid.w, grid.y), (grid0.x, grid0.w, grid0.y + band.h), "the grid stays where it was, under the band");
    let t = r.theme().clone();
    let w = r.w as i32;
    for y in 0..grid.h.min(grid0.h) {
        for x in grid.x..grid.right() {
            let was = before[((grid0.y + y) * w + x) as usize];
            let now = r.buf[((grid.y + y) * w + x) as usize];
            assert_eq!(now, blend(was, t.bg, t.stale_alpha), "at ({x}, {}): the old grid under the background's wash", grid.y + y);
        }
    }
    // The band is drawn, not washed: its surface is the theme's `alt`.
    assert_eq!(r.buf[((band.y + band.h / 2) * w + band.x + 1) as usize], t.alt);
    assert_eq!(r.tab().stale().map(|s| (s.name(), s.rows_label())), Some(("t", "3 rows".to_string())));

    // Its messages can be read meanwhile, and the stale result is a click away again.
    click_sub_tab(&mut r, View::Messages);
    assert_eq!(r.tab().view(), View::Messages);
    assert!(r.tab().stale().is_some(), "still kept");
    click_sub_tab(&mut r, View::Stale);
    assert_eq!(r.tab().view(), View::Stale);

    // The run's first result set takes its place, live.
    run.statement(&mut r, 0, 0..15);
    run.columns(&mut r, 0, &["b"]);
    assert!(r.tab().stale().is_none());
    assert_eq!(r.tab().view(), View::Result(0));
    assert_eq!(r.tab().current_result().map(|x| x.name.as_str()), Some("u"));
    run.rows(&mut r, 0, &[7]);
    run.result(&mut r, 0, ResultState::Complete);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT b FROM u"]);
}

/// A run that ends without a result set drops the stale result as it ends, and the messages
/// say how: an error, a cancel, a statement that changed rows.
#[test]
fn a_run_without_a_result_drops_the_stale_one_as_it_ends() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT nope");
    r.start(tab).failed(&mut r, DbError::new(Stage::Query, "no such column: nope"));
    assert!(r.tab().stale().is_none());
    assert_eq!(r.tab().view(), View::Messages);
    assert!(r.messages(tab).iter().any(|m| m.contains("no such column: nope")), "{:?}", r.messages(tab));

    let Some(mut r) = rig_with_a_result() else { return };
    r.run_all("SELECT a FROM t");
    let run = r.start(tab);
    assert_eq!(r.tab().view(), View::Stale);
    run.cancelled(&mut r, &[]);
    assert!(r.tab().stale().is_none());
    assert_eq!(r.tab().view(), View::Messages);
    assert!(r.messages(tab).iter().any(|m| m == "Cancelled."), "{:?}", r.messages(tab));

    let Some(mut r) = rig_with_a_result() else { return };
    let sql = "UPDATE t SET a = 1 WHERE b = 2";
    r.run_all(sql);
    let run = r.start(tab);
    run.statement(&mut r, 0, 0..sql.len());
    run.statement_done(&mut r, 0, Summary { rows_affected: Some(3), ..Summary::default() });
    assert_eq!(r.tab().view(), View::Stale, "until the run ends");
    run.end(&mut r, Summary { rows_affected: Some(3), ..Summary::default() }, None);
    assert!(r.tab().stale().is_none());
    assert_eq!(r.tab().view(), View::Messages);
    assert!(r.layout().band.is_empty(), "no band once the run ended");
}

/// While the result is stale nothing acts on it: Ctrl+E and Ctrl+Shift+P say why they do
/// nothing, an export dialog opened on it before the run started refuses, the cell viewer shows
/// no cell of it, Ctrl+C copies nothing, a header click does not sort and typing does not
/// filter. Once the run's result is here, all of them work on that one.
#[test]
fn nothing_acts_on_the_stale_result() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    r.focus(Focus::Results);
    r.key(NamedKey::F3, NONE);
    assert!(r.viewer().cell_key().is_some(), "the viewer shows a cell of the live result");
    // Where column a's header is, as a click would find it.
    let header_x = {
        let (g, res) = (r.layout().grid, r.tab().current_result().unwrap());
        let rn = res.grid.body().x - g.x;
        g.x + rn + res.grid.column_widths()[0] / 2
    };
    r.host.clipboard = None;

    // The next run is sent, the export dialog opened on the result that still shows, then the
    // run starts.
    r.set_sql("SELECT b FROM u");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.chord("e", M::CONTROL);
    assert!(r.top::<ExportForm>().is_some());
    let run = r.start(tab);
    assert_eq!(r.tab().view(), View::Stale);
    r.key(NamedKey::Enter, NONE);
    let f = r.modal::<ExportForm>();
    assert_eq!(f.notes().iter().map(|n| n.text.as_str()).collect::<Vec<_>>(), [stale_note("export")], "the dialog refuses");
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert!(!r.export_running());

    assert!(r.viewer().cell_key().is_none(), "the viewer shows no cell of the stale result");
    r.chord("e", M::CONTROL);
    assert!(r.no_modal());
    assert_eq!(r.notice(), Some(stale_note("export").as_str()));
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.no_modal());
    assert_eq!(r.notice(), Some(stale_note("pin").as_str()));
    r.focus(Focus::Results);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard, None);
    assert_eq!(r.notice(), Some(stale_note("copy").as_str()));
    r.click(header_x, r.layout().grid.y + 6, MouseButton::Left);
    assert!(r.no_modal());
    assert!(!r.notice().is_some_and(|n| n.starts_with("Sorted")), "{:?}", r.notice());
    r.type_text("2");
    assert!(!r.tab().stale().unwrap().filter_shown(), "typing does not filter it");
    assert!(r.layout().filter.is_empty());
    assert!(r.tab().current_result().is_none());

    // The run's own result: the viewer follows its cell, and export opens on it.
    run.select(&mut r, "b", &[7]);
    run.done(&mut r);
    assert!(r.viewer().cell_key().is_some(), "the viewer shows a cell of the new result");
    r.chord("e", M::CONTROL);
    assert!(r.top::<ExportForm>().is_some());
}

/// A click on the stale result's sub-tab lands on the last frame's strip: when its run ended
/// before the frame after, the tab is gone, and the click leaves the messages showing rather
/// than a view of a result that is not there.
#[test]
fn a_click_on_a_stale_tab_that_went_keeps_the_messages() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT nope");
    let run = r.start(tab);
    let strip = r.layout().result_tabs;
    let y = strip.y + strip.h / 2;
    let x = (strip.x..strip.right()).find(|&x| r.tab().result_tabs().hit(x as f64, y as f64) == Some(View::Stale)).expect("the stale sub-tab");

    let error = DbError::new(Stage::Query, "no such column: nope");
    run.send_undrawn(&mut r, RunEvent::Done { summary: Summary { error: Some(error), ..Summary::default() }, recorded: false });
    assert!(r.tab().stale().is_none());
    let (x, y) = (f64::from(x + 2), f64::from(y));
    r.input_undrawn(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.input_undrawn(Input::Release { x, y, button: MouseButton::Left });
    assert_eq!(r.tab().view(), View::Messages);
}

/// A click on a result's sub-tab lands on the last frame's strip too: when the next run
/// started before the frame after, that result is no longer one of the tab's (it is kept
/// stale), and the click leaves the stale result showing rather than naming a result the tab
/// does not have, which showed nothing.
#[test]
fn a_click_on_a_results_tab_that_went_keeps_the_stale_one() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT b FROM u");
    let strip = r.layout().result_tabs;
    let y = strip.y + strip.h / 2;
    let x = (strip.x..strip.right()).find(|&x| r.tab().result_tabs().hit(x as f64, y as f64) == Some(View::Result(0))).expect("the result's sub-tab");

    r.last_run(tab).send_undrawn(&mut r, RunEvent::Started);
    assert_eq!(r.tab().view(), View::Stale);
    assert!(r.tab().results().is_empty());
    let (x, y) = (f64::from(x + 2), f64::from(y));
    r.input_undrawn(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.input_undrawn(Input::Release { x, y, button: MouseButton::Left });
    assert_eq!(r.tab().view(), View::Stale, "the click named a result the tab no longer has");
}

/// The export dialog writes the result it was opened on or none: when the run after has
/// replaced that result by the time the dialog is confirmed, the dialog says so rather than
/// writing the new run's rows (or running the old SQL again) under the old result's name.
#[test]
fn an_export_dialog_does_not_write_the_result_that_replaced_its_own() {
    let Some(mut r) = rig_with_a_result() else { return };
    let tab = r.tab_id();
    r.set_sql("SELECT b FROM u");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.chord("e", M::CONTROL);
    assert!(r.top::<ExportForm>().is_some());
    let run = r.start(tab);
    run.select(&mut r, "b", &[7]);
    run.done(&mut r);
    assert_eq!(r.tab().current_result().map(|x| x.name.as_str()), Some("u"));

    r.key(NamedKey::Enter, NONE);
    let f = r.modal::<ExportForm>();
    let notes: Vec<_> = f.notes().iter().map(|n| n.text.clone()).collect();
    assert!(notes.len() == 1 && notes[0].starts_with("The result this dialog was opened on is gone"), "{notes:?}");
    assert!(!r.export_running());
}

/// What a dialog or the chart setup says once the result it was opened on is gone.
const GONE: &str = "That result is gone: a run since replaced it";

/// One statement over the whole SQL of `run`, with one complete result of `rows` in the
/// integer columns `x` and `y`.
fn two_columns(run: &Run, r: &mut Rig, y: &str, rows: &[[i64; 2]]) {
    run.statement(r, 0, 0..run.sql.len());
    run.columns(r, 0, &["x", y]);
    let mut b = ChunkBuilder::new(2);
    for row in rows {
        for v in row {
            b.push_i64(*v);
        }
        b.end_row();
    }
    run.send(r, RunEvent::Rows { set: 0, chunk: Arc::new(b.take().unwrap()) });
    run.result(r, 0, ResultState::Complete);
    run.statement_done(r, 0, Summary { result_sets: 1, rows: rows.len() as u64, ..Summary::default() });
}

/// A scripted rig on SQLite whose tab shows the result of `SELECT x, n FROM t` as a chart,
/// drawn, and has sent `SELECT x, m FROM u`, not started yet; `None` when no font is
/// installed.
fn rig_with_a_chart_and_a_run_sent() -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    let tab = r.tab_id();
    r.run_all("SELECT x, n FROM t");
    let run = r.start(tab);
    two_columns(&run, &mut r, "n", &[[1, 10], [2, 20], [3, 30]]);
    run.done(&mut r);
    r.run_all("SELECT x, m FROM u");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert!(r.tab().current_result().is_some_and(|x| x.chart.drawn().is_some()), "the chart is drawn");
    Some(r)
}

/// A left click on control `hit` of the result strip.
fn press_strip(r: &mut Rig, hit: StripHit) {
    let b = r.tab().result_tabs().controls.rect(hit).unwrap_or_else(|| panic!("{hit:?} is not in the strip"));
    r.click(b.x + b.w / 2, b.y + b.h / 2, MouseButton::Left);
}

/// The run sent last plays its start and its result, `m` by `x`, then ends.
fn replace_the_result(r: &mut Rig) {
    let tab = r.tab_id();
    let run = r.start(tab);
    two_columns(&run, r, "m", &[[1, 5], [2, 6]]);
    run.done(r);
}

/// The name of the second column of the result that shows.
fn second_column(r: &Rig) -> Option<String> {
    r.tab().current_result().and_then(|x| x.set.columns().get(1)).map(|c| c.name.clone())
}

/// The chart setup sets up the chart of the result it was opened on or none. A run's start
/// and its first result can come in one batch, with no frame between them: the result that
/// took the place of the setup's is not changed by a press in the setup, which closes saying
/// why, nor is the setup left open over it by the next frame.
#[test]
fn the_chart_setup_does_not_set_up_the_result_that_replaced_its_own() {
    for press in [true, false] {
        let Some(mut r) = rig_with_a_chart_and_a_run_sent() else { return };
        let tab = r.tab_id();
        press_strip(&mut r, StripHit::Setup);
        assert!(r.setup_open());
        let kept = r.tab().chart().columns;

        let run = r.last_run(tab);
        run.send_undrawn(&mut r, RunEvent::Started);
        run.send_undrawn(&mut r, RunEvent::StatementStarted { index: 0, range: 0..run.sql.len() });
        run.send_undrawn(&mut r, RunEvent::Columns { set: 0, columns: int_columns(&["x", "m"]) });
        if press {
            r.setup_press(SetupHit::Y(1));
        } else {
            r.draw();
        }
        assert!(!r.setup_open(), "the setup closes (pressed: {press})");
        assert_eq!(r.tab().chart().columns, kept, "the tab's chart is as it was (pressed: {press})");
        assert_eq!(second_column(&r).as_deref(), Some("m"));
        assert_eq!(r.notice(), press.then_some(GONE));
    }
}

/// The question for a reference line's value draws the line on the result it was asked for:
/// answered once a run's result took that one's place, it draws none, and says why.
#[test]
fn a_reference_line_is_not_drawn_on_the_result_that_replaced_its_own() {
    let Some(mut r) = rig_with_a_chart_and_a_run_sent() else { return };
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("More…");
    r.menu_pick("Line at a value…");
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::ReferenceValue { .. })));
    replace_the_result(&mut r);

    r.type_text("5");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(second_column(&r).as_deref(), Some("m"));
    assert_eq!(r.tab().current_result().unwrap().chart.widget().reference(), None);
    assert_eq!(r.notice(), Some(GONE));
}

/// The path prompt for a chart's picture saves the chart it was opened on: confirmed once a
/// run's result took that one's place, it writes nothing, and says why.
#[test]
fn a_charts_picture_is_not_saved_from_the_result_that_replaced_its_own() {
    let Some(mut r) = rig_with_a_chart_and_a_run_sent() else { return };
    let d = r.dir.path().to_path_buf();
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("More…");
    r.menu_pick("Save the picture as SVG…");
    r.modal_mut::<PathPrompt>().set_text(&d.join("a").display().to_string());
    replace_the_result(&mut r);
    assert!(r.tab().current_result().is_some_and(|x| x.chart.drawn().is_some()), "the new result's chart is drawn");

    r.key(NamedKey::Enter, NONE);
    assert!(!d.join("a.svg").exists());
    assert_eq!(r.notice(), Some(GONE));
    assert!(r.top::<PathPrompt>().is_some(), "the prompt stays, saying why");
}

/// The question to load the rest of a paused result loads that result's rest or nothing: the
/// next run, sent before the question was answered, pauses on a result of its own, whose rest
/// is not loaded by it.
#[test]
fn loading_the_rest_does_not_load_the_result_that_replaced_its_own() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2, 3]);
    first.pause(&mut r, 0);
    r.run_all("SELECT m FROM big");
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::LoadRest { .. })));

    // The paused run is given up for the next, which pauses too.
    first.cancelled(&mut r, &[0]);
    let second = r.start(tab);
    second.statement(&mut r, 0, 0..second.sql.len());
    second.columns(&mut r, 0, &["m"]);
    second.rows(&mut r, 0, &[4, 5, 6]);
    second.pause(&mut r, 0);
    let fetches = commands(&r.rec, "FetchMore").len();

    r.confirm_with("Load the rest");
    assert!(!r.tab().loading_rest());
    assert_eq!(commands(&r.rec, "FetchMore").len(), fetches, "nothing is fetched");
    assert_eq!(r.notice(), Some(GONE));
}

/// The chart setup belongs to its tab's result: once another tab comes to show under it (the
/// COMMIT that closing that one waited for failed), the next frame closes it, and a press in it
/// before that frame changes nothing in the tab out of sight and writes nothing into the one
/// that shows.
#[test]
fn the_chart_setup_closes_once_another_tab_shows() {
    for hit in [None, Some(SetupHit::Y(1)), Some(SetupHit::Write)] {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
        r.chord("t", M::CONTROL);
        let closing = super::transactions::open_transaction(&mut r);
        super::transactions::commit_and_close(&mut r);
        r.chord("t", M::CONTROL);
        let charted = r.tab_id();
        r.run_all("SELECT x, n, m FROM t");
        let run = r.start(charted);
        run.select(&mut r, "x", &[1, 2, 3]);
        run.done(&mut r);
        r.focus(Focus::Results);
        r.key(NamedKey::F4, NONE);
        press_strip(&mut r, StripHit::Setup);
        assert!(r.setup_open());
        let kept = r.tab().chart().columns;
        let text = r.tab_of(closing).editor().text();

        let e = DbError::new(Stage::Query, "FOREIGN KEY constraint failed");
        let run = r.start(closing);
        run.statement(&mut r, 0, 0..run.sql.len());
        run.statement_done(&mut r, 0, Summary { error: Some(e.clone()), ..Summary::default() });
        run.state(&mut r, TabState::Idle);
        // The run's end shows the tab whose COMMIT failed; no frame comes before the press.
        run.send_undrawn(&mut r, RunEvent::Done { summary: Summary { error: Some(e), ..Summary::default() }, recorded: false });
        assert_eq!(r.tab_id(), closing, "the tab whose COMMIT failed shows");
        match hit {
            Some(hit) => r.setup_press(hit),
            None => r.draw(),
        }
        assert!(!r.setup_open(), "the setup closes ({hit:?})");
        assert_eq!(r.tab_of(charted).chart().columns, kept, "the chart out of sight is as it was ({hit:?})");
        assert_eq!(r.tab_of(closing).editor().text(), text, "nothing is written into the tab that shows ({hit:?})");
        if hit.is_some() {
            assert_eq!(r.notice(), Some("That tab no longer shows: nothing was done"));
        }
    }
}
