//! A `DELETE` or `UPDATE` without a `WHERE` asks before it runs, on every connection: what the
//! question says, that no way to run SQL goes around it, and that one run asks once.

use super::*;

/// The run commands sent, from any tab.
fn runs(r: &Rig) -> usize {
    commands(&r.rec, "Run").len()
}

fn warnings(r: &Rig) -> &[String] {
    &r.safety_card().warnings
}

fn asks(r: &Rig) -> bool {
    matches!(r.top::<Confirm>(), Some(Confirm::Run { .. }))
}

/// On Local, without an environment, on dev, staging and prod alike, both statements ask, once,
/// and say which table loses or changes every row; Cancel has the focus. Off production every
/// other write runs as before, and the strip is the connection's own, never production's.
#[test]
fn it_asks_on_every_connection() {
    let conns = [("Plain", ""), ("Shop dev", "env = \"dev\""), ("Shop staging", "env = \"staging\""), ("Shop prod", "env = \"prod\"")]
        .map(|(name, env)| sqlite_conn(&name.to_lowercase().replace(' ', "-"), name, "a.sqlite", env));
    let Some(mut r) = Rig::builder().connections(&conns.concat()).scripted() else { return };
    for (name, prod) in [("local", false), ("Plain", false), ("Shop dev", false), ("Shop staging", false), ("Shop prod", true)] {
        r.switch_to(name);
        for (sql, says) in [
            ("DELETE FROM orders", "The DELETE has no WHERE: it deletes every row of orders"),
            ("UPDATE orders SET paid = 1;", "The UPDATE has no WHERE: it changes every row of orders"),
        ] {
            let before = runs(&r);
            r.run_all(sql);
            assert!(asks(&r), "{name}: {sql}");
            assert_eq!(warnings(&r), [says], "{name}");
            let card = r.safety_card();
            assert_eq!(card.title, format!("Run 1 write on {}?", r.tab().connection().name));
            assert_eq!(card.focused_button(), Some("Cancel"));
            let (strip, verdict) = (card.env.as_ref().unwrap(), card.verdict.as_ref().unwrap());
            assert_eq!((strip.solid, verdict.hot), (prod, prod), "{name}: only production looks like it");
            assert_eq!(strip.word.as_deref() == Some("prod"), prod, "{name}: {:?}", strip.word);
            r.key(NamedKey::Enter, NONE);
            assert!(r.no_modal() && runs(&r) == before, "Enter cancels");
            // Answered with the keyboard: it runs, and nothing asks again.
            r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
            r.key(NamedKey::ArrowRight, NONE);
            r.wait_armed();
            r.key(NamedKey::Enter, NONE);
            assert!(r.no_modal(), "one question for one run");
            assert_eq!(runs(&r), before + 1);
            let run = r.start(r.tab_id());
            run.done(&mut r);
        }
        let before = runs(&r);
        r.run_all("DELETE FROM orders WHERE id = 1");
        assert_eq!((asks(&r), runs(&r)), (prod, before + usize::from(!prod)), "{name}: with a WHERE only production asks");
        if prod {
            assert!(warnings(&r).is_empty());
            r.key(NamedKey::Escape, NONE);
        }
    }
}

/// The run button by mouse, once the question has been up a moment; a click outside cancels.
#[test]
fn it_is_answered_with_the_mouse() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.run_all("DELETE FROM orders");
    let run = r.safety_card().button_rect(1).expect("drawn");
    r.click(run.x + 4, run.y + 4, MouseButton::Left);
    assert!(asks(&r) && runs(&r) == 0, "a click meant for what was under it");
    r.click(4, 4, MouseButton::Left);
    assert!(r.no_modal() && runs(&r) == 0);
    r.run_all("DELETE FROM orders");
    r.wait_armed();
    r.click(run.x + 4, run.y + 4, MouseButton::Left);
    assert!(r.no_modal());
    assert_eq!(runs(&r), 1);
}

/// What runs is what is looked at: the statement under the cursor, and a selection that leaves
/// the `WHERE` out.
#[test]
fn the_text_that_runs_decides() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("DELETE FROM orders WHERE id = 1;\nDELETE FROM lines;");
    r.key(NamedKey::Home, M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(r.no_modal(), "the first statement has one");
    r.start(r.tab_id()).done(&mut r);
    r.key(NamedKey::End, M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(warnings(&r), ["The DELETE has no WHERE: it deletes every row of lines"]);
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::Home, M::CONTROL);
    for _ in 0.."DELETE FROM orders".len() {
        r.key(NamedKey::ArrowRight, M::SHIFT);
    }
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(warnings(&r), ["The DELETE has no WHERE: it deletes every row of orders"]);
    assert_eq!(r.safety_card().code.len(), 1);
}

/// In a batch the card names the statement by the number its line has, and marks its lines.
#[test]
fn a_batch_says_which_statement() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.run_all("INSERT INTO log VALUES (1);\nDELETE FROM orders WHERE id = 1;\nUPDATE orders\nSET paid = 1;\nSELECT 1");
    assert_eq!(warnings(&r), ["The UPDATE in statement 3 has no WHERE: it changes every row of orders"]);
    let lines: Vec<(Option<usize>, bool)> = r.safety_card().code.iter().map(|l| (l.part, l.alert)).collect();
    assert_eq!(lines, [(Some(0), false), (Some(1), false), (Some(2), true), (None, true), (Some(3), false)]);
    r.key(NamedKey::Escape, NONE);
    // Limited in another way: no claim on every row.
    r.run_all("DELETE FROM orders LIMIT 5");
    assert_eq!(warnings(&r), ["The DELETE on orders has no WHERE"]);
}

/// "Refresh all" on Local runs the tab's query once the pins are here: its question comes
/// before the refresh, and none after.
#[test]
fn refreshing_the_pins_asks_for_the_query_after_it() {
    let pin = |name: &str, sql: &str| PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: sql.into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    let refresh = |r: &mut Rig| {
        r.sidebar_select(Row::Local);
        r.key(NamedKey::ContextMenu, NONE);
        r.key(NamedKey::ArrowDown, NONE);
        r.key(NamedKey::ArrowDown, NONE);
        r.key(NamedKey::Enter, NONE);
    };
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let refreshes = |r: &Rig| commands(&r.rec, "RefreshPins").len();
    r.event(Event::Pins(vec![pin("p1", "SELECT 1")]));
    r.switch_to("local");
    let (tab, i) = (r.tab_id(), r.tabs().active_index());
    r.editor_mut(i).set_text("DELETE FROM notes");
    refresh(&mut r);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::RefreshPins { .. })));
    assert_eq!(r.safety_card().title, "Refresh the pins, then run 1 write on Local?");
    assert_eq!(warnings(&r), ["The DELETE has no WHERE: it deletes every row of notes"]);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal() && refreshes(&r) == 0, "Cancel: neither");
    refresh(&mut r);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(r.safety_card().focused_button(), Some("Refresh and run"));
    r.wait_armed();
    r.key(NamedKey::Enter, NONE);
    assert_eq!((refreshes(&r), runs(&r)), (1, 0));
    // What was asked about is what runs, not what is typed meanwhile.
    r.editor_mut(i).set_text("DELETE FROM other");
    r.refresh_done(0, Ok(()));
    assert!(r.no_modal(), "asked already");
    assert_eq!(r.sent_runs(tab), ["DELETE FROM notes"]);
    r.start(tab).done(&mut r);

    // A pin that writes is asked about anyway: one question says both.
    r.event(Event::Pins(vec![pin("p1", "UPDATE queue SET seen = 1 RETURNING id")]));
    r.editor_mut(i).set_text("DELETE FROM notes");
    refresh(&mut r);
    let body = r.confirm_dialog().body.plain();
    for part in
        ["The UPDATE has no WHERE: it changes every row of queue.", "Then this tab's query runs. The DELETE has no WHERE: it deletes every row of notes."]
    {
        assert!(body.contains(part), "{part}: {body}");
    }
    r.confirm_with("Run them again");
    assert!(r.no_modal());
    assert_eq!(refreshes(&r), 2);
}

/// Pinning a result runs its SQL again: the pin form is that run's question, and says it too.
#[test]
fn pinning_says_it_too() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("CREATE TABLE acc (id INTEGER, bal INTEGER);\nINSERT INTO acc VALUES (1, 100), (2, 200)");
    assert!(r.no_modal());
    r.run_to_end("UPDATE acc SET bal = bal + 1 RETURNING bal");
    assert_eq!(r.tab().results()[0].set.rows(), 2, "it ran, once confirmed");
    r.chord("P", M::CONTROL | M::SHIFT);
    let message = r.modal::<PinForm>().message();
    assert!(message.contains("The UPDATE has no WHERE: it changes every row of acc."), "{message}");
}

/// The card, dark and light, at the smallest window and at twice the size: the buttons and the
/// warning show in each. Where the code does not fit it scrolls, and none of it is covered.
#[test]
fn the_question_is_drawn() {
    let conns = format!("{}{}", sqlite_conn("d", "Shop dev", "d.sqlite", "env = \"dev\""), sqlite_conn("p", "Shop prod", "p.sqlite", "env = \"prod\""));
    let variants =
        [("dark", Theme::default(), 1.0, (1280, 800)), ("dark-small", Theme::default(), 1.0, (480, 300)), ("light-2x", Theme::of(LATTE), 2.0, (960, 600))];
    let batch = "INSERT INTO log (what) VALUES ('fix');\nDELETE FROM orders WHERE id = 1;\nUPDATE orders\nSET paid = 1, paid_at = CURRENT_TIMESTAMP;\nSELECT count(*) FROM orders";
    for (name, theme, scale, (w, h)) in variants {
        let error = theme.error;
        let Some(mut r) = Rig::builder().connections(&conns).theme(theme, scale).window(w, h).scripted() else { return };
        for (conn, sql, shot) in [("local", "DELETE FROM notes", "local"), ("Shop dev", batch, "dev"), ("Shop prod", batch, "prod")] {
            r.switch_to(conn);
            r.run_all(sql);
            r.draw();
            let card = r.safety_card();
            let (panel, button) = (card.rect(), card.button_rect(1).unwrap());
            assert!(button.y > panel.y && button.bottom() <= r.h as i32 && button.right() <= r.w as i32, "{name}: {button:?}");
            let red = (panel.y..button.y)
                .flat_map(|y| (panel.x..panel.right()).map(move |x| (x, y)))
                .filter(|&(x, y)| r.buf[(y as u32 * r.w + x as u32) as usize] & 0xff_ffff == error & 0xff_ffff)
                .count();
            assert!(red > 20, "{name}, {shot}: the warning is in the error colour");
            if (w, sql) == (480, batch) {
                assert_eq!(r.safety_card().code_rows(), (0, 5));
                for _ in 0..5 {
                    r.key(NamedKey::ArrowDown, NONE);
                }
                assert!(r.safety_card().code_rows().0 > 0, "the last rows are a key away");
            }
            r.key(NamedKey::Escape, NONE);
        }
    }
}
