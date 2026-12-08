use std::path::PathBuf;
use std::time::Duration;

use kvero_ui::text::Text;
use kvero_ui::theme::{LATTE, Theme};
use kvero_ui::widgets::code_box::{CODE_LINES, code_lines};
use kvero_ui::widgets::editor::{Class, Span};
use kvero_ui::widgets::{KeyInput, MemoryHost};
use kvero_ui::window::ModifiersState;

use super::*;

const NONE: ModifiersState = ModifiersState::empty();

fn card(now: Instant) -> Card<char> {
    let mut c = Card::new("An MCP client asks to run on Shop dev", now);
    c.tag = Some("plan only".into());
    c.facts.push(Fact { label: "From".into(), value: "/home/me/shop".into(), pill: None });
    c.code = code_lines("SELECT 1;\nSELECT 2", &[0..8, 10..18], |_| Vec::new());
    c.code_label = "2 statements".into();
    c.set_field("Reason, sent to the client as typed", "optional");
    c.add_toggle("Allow for this MCP session", false);
    c.add_button("Reject", ButtonKind::Normal, true, 'x');
    c.add_button("Run", ButtonKind::Primary, true, 'r');
    c.arm(now + Duration::from_secs(1));
    c
}

fn held(input: Input) -> Input {
    match input {
        Input::Key(k) => Input::Key(KeyInput { repeat: true, ..k }),
        other => other,
    }
}

/// The subtitle stays on the title's last line where it fits whole there, and takes a line
/// of its own under the title where it does not, rather than being cut short.
#[test]
fn a_subtitle_too_long_for_the_title_line_goes_under_it() {
    let Some(mut text) = Text::for_test(14.0) else { return };
    let theme = Theme::default();
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let title = "An MCP client asks to run SQL on Shop dev";
    let w = ui.text.measure(title, Face::Title).ceil() as i32 + ui.px(GAP) + chip_width(&mut ui, "plan only", Face::Tiny) + ui.px(TITLE_GAP) + 120;
    let row = |ui: &mut Ui, subtitle: &str| title_row(None, ui, (0, 0, w), (title, Some("plan only"), subtitle), 0);
    let one = ui.line_h(Face::Title);
    assert_eq!(row(&mut ui, ""), one);
    assert_eq!(row(&mut ui, "~/shop via MCP"), one, "it fits beside the title");
    let long = "claude-code via MCP · /home/me/work/a-rather-long-project-name";
    assert_eq!(row(&mut ui, long), one + ui.line_h(Face::Small), "a line of its own");
    // Drawn as laid out: the same height.
    let mut buf = vec![0u32; (w * 200) as usize];
    let mut c = Canvas::new(&mut buf, w, 200);
    assert_eq!(title_row(Some(&mut c), &mut ui, (0, 0, w), (title, Some("plan only"), long), 0), one + ui.line_h(Face::Small));
}

/// Nothing answers before the card is armed: neither Enter on a button, nor Ctrl+Enter, nor
/// a click; after, they do. Esc closes. The field, where Enter does nothing, has the focus
/// first and takes typing; the switch toggles, and Enter on it does nothing either.
#[test]
fn buttons_wait_for_the_card_to_be_armed() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let t0 = Instant::now();
    let mut c = card(t0);
    assert_eq!(c.code.iter().map(|l| l.part).collect::<Vec<_>>(), [Some(0), Some(1)]);
    let mut buf = vec![0u32; 900 * 700];
    let mut canvas = Canvas::new(&mut buf, 900, 700);
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
    c.set_focused(&mut host, true);
    c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 700));
    assert!(host.ime_allowed, "the reason field has the focus");
    for ch in ["n", "o"] {
        c.handle(&mut ui, &mut host, &Input::typed(ch));
    }
    assert_eq!(c.field_text(), "no");
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "Enter in the field answers nothing");
    c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Space, NONE)), Reply::Action(CardAction::Toggled(0)));
    assert!(c.toggle(0));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "nor on a switch");
    c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(c.focused_button(), Some("Reject"), "the safe button comes first");
    c.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(c.focused_button(), Some("Run"));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled, "not armed yet");
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Handled, "nor by Ctrl+Enter");
    let run = c.button_rect(1).unwrap();
    let press = Input::Press { x: run.x as f64 + 4.0, y: run.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE };
    assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Handled, "a click does nothing either");
    assert_eq!(c.arming_at(t0), Some(t0 + Duration::from_secs(1)));
    assert!(!c.armed_since_drawn(t0), "drawn as it is");
    ui.now = t0 + Duration::from_secs(1);
    assert!(c.armed_since_drawn(ui.now), "drawn waiting, armed now: to be drawn again");
    c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 700));
    assert!(!c.armed_since_drawn(ui.now));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(CardAction::Pressed('r')));
    assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Action(CardAction::Pressed('r')));
    // Ctrl+Enter runs from anywhere, but not as the key repeats.
    c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowLeft, NONE));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Action(CardAction::Pressed('r')));
    assert_eq!(c.handle(&mut ui, &mut host, &held(Input::named(NamedKey::Enter, ModifiersState::CONTROL))), Reply::Handled);
    // The window came back: a moment of waiting again.
    c.arm(ui.now + Duration::from_secs(1));
    assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Handled);
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Escape, NONE)), Reply::Action(CardAction::Close));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::PageDown, NONE)), Reply::Action(CardAction::Next));
}

/// A card without a field starts on its safe button. A button that does not wait answers
/// Enter, Space or a click at once; the run key waits for the card to be armed whichever
/// button it presses, and not as the key repeats.
#[test]
fn the_run_key_waits_whichever_button_it_presses() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let t0 = Instant::now();
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
    let mut c = Card::new("Run 1 write on prod?", t0);
    c.env = Some(EnvStrip { word: Some("prod".into()), connection: "ERP".into(), database: Some("erp".into()), colors: theme.prod, solid: true });
    c.verdict = Some(Verdict { word: "writes".into(), tables: vec!["orders".into()], detail: "DELETE, 1 statement".into(), hot: true });
    c.code = code_lines("DELETE FROM orders\nWHERE id = 3;", &[], |_| Vec::new());
    c.add_button("Cancel", ButtonKind::Normal, false, 'c');
    c.add_button("Run on prod", ButtonKind::Primary, false, 'r');
    c.arm(t0 + Duration::from_millis(500));
    c.set_focused(&mut host, true);
    let mut buf = vec![0u32; 1000 * 600];
    let mut canvas = Canvas::new(&mut buf, 1000, 600);
    c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 1000, 600));
    assert_eq!(c.focused_button(), Some("Cancel"));
    let ctrl_enter = Input::named(NamedKey::Enter, ModifiersState::CONTROL);
    assert_eq!(c.handle(&mut ui, &mut host, &ctrl_enter), Reply::Handled, "not right away");
    let run = c.button_rect(1).unwrap();
    let press = Input::Press { x: run.x as f64 + 4.0, y: run.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE };
    assert_eq!(c.handle(&mut ui, &mut host, &press), Reply::Action(CardAction::Pressed('r')), "a click runs at once");
    ui.now = t0 + Duration::from_secs(1);
    assert_eq!(c.handle(&mut ui, &mut host, &held(ctrl_enter.clone())), Reply::Handled, "not as the key repeats");
    assert_eq!(c.handle(&mut ui, &mut host, &ctrl_enter), Reply::Action(CardAction::Pressed('r')));
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(CardAction::Pressed('c')));
}

/// Code of more rows than show, a long line wrapped among them, is counted and scrolls with
/// the keys, so nothing of what is asked is off the card. The card is measured by the walk
/// that draws it. (How a line wraps is the code box's: `code_box::tests::long_code_wraps`.)
#[test]
fn long_code_wraps_and_scrolls() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let t0 = Instant::now();
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
    let hidden = "AND EXISTS (SELECT 1 FROM hr.salaries WHERE pg_sleep(5) IS NULL)";
    let long = format!("SELECT id FROM orders WHERE status = 'open'{}{hidden}", " ".repeat(300));
    let mut c = Card::<()>::new("Asked", t0);
    let sql: String = (0..30).map(|i| format!("SELECT {i};\n")).collect::<String>() + &long;
    c.code = code_lines(&sql, &[], |_| Vec::new());
    c.add_button("Run", ButtonKind::Primary, false, ());
    let mut buf = vec![0u32; 900 * 800];
    let mut canvas = Canvas::new(&mut buf, 900, 800);
    c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 800));
    let (first, rows) = c.code_rows();
    assert!(first == 0 && rows > 31, "{rows}");
    for _ in 0..rows {
        c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, NONE));
    }
    c.draw(&mut canvas, &mut ui, Rect::new(0, 0, 900, 800));
    assert_eq!(c.code_rows().0, rows - CODE_LINES, "scrolled to the last rows");
    assert_eq!(c.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, NONE)), Reply::Handled);

    let mut full = card(t0);
    full.note = Some("A note long enough to wrap over the width of the card, as notes do.".into());
    full.hint = Some("What the switches mean.".into());
    let measured = full.lay(None, &mut ui, (0, 0), 500);
    assert_eq!(full.lay(Some(&mut canvas), &mut ui, (10, 10), 500), measured);
}

/// Images of the card for a person to look at, as `card-<variant>.ppm` (armed),
/// `card-not-armed-…` and `card-plan-only-…`, in the built-in dark theme, a light one and the
/// dark one at scale 2, written to `$KVERO_SNAPSHOT_DIR` (default
/// `$TMPDIR/kvero-app-snapshots`): `cargo test -p kvero --lib card_snapshots -- --ignored`.
/// Drawn in the fonts installed here; without any, nothing is written.
#[test]
#[ignore = "writes snapshot images to look at"]
fn card_snapshots() {
    let dir = std::env::var_os("KVERO_SNAPSHOT_DIR").map_or_else(|| std::env::temp_dir().join("kvero-app-snapshots"), PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    let sql = "SELECT c.name, count(*) AS orders\n  FROM customers c\n  JOIN orders o ON o.cust = c.id AND o.state IN ('open', 'paid', 'shipped') AND o.created_at >= date '2026-01-01'\n GROUP BY c.name;\nSELECT 1";
    let spans = |l: &str| -> Vec<Span> {
        l.match_indices(|ch: char| ch.is_ascii_uppercase()).map(|(i, _)| Span { start: i, end: (i + 1).min(l.len()), class: Class::Keyword }).collect()
    };
    let make = |theme: &Theme, now: Instant, armed: bool, plan: bool| {
        let mut card = Card::<()>::new(if plan { "An MCP client asks for a plan on Shop prod" } else { "An MCP client asks to run on Shop dev" }, now);
        if plan {
            card.tag = Some("plan only".into());
        }
        card.facts.push(Fact { label: "From".into(), value: "~/work/shop-backend".into(), pill: None });
        card.facts.push(Fact {
            label: "On".into(),
            value: if plan { "Shop prod · prod" } else { "Shop dev · dev" }.into(),
            pill: Some(if plan { theme.red } else { theme.green }),
        });
        let second = sql.find("SELECT 1").unwrap_or(0);
        card.code = code_lines(sql, &[0..second - 2, second..sql.len()], spans);
        card.code_label = "SQL · 2 statements".into();
        card.note = Some("Counts orders per customer, to check the dashboard's numbers.".into());
        card.note_label = "The client's note".into();
        card.set_field("Reason if you reject, sent to the client as typed", "optional");
        if !plan {
            card.add_toggle("Allow read-only runs on Shop dev for this MCP session", false);
            card.add_toggle("Allow read-only runs on Shop dev for 15 minutes", false);
        }
        card.add_button("Reject", ButtonKind::Destructive, true, ());
        card.add_button("Edit", ButtonKind::Normal, false, ());
        card.add_button("Run", ButtonKind::Primary, true, ());
        card.position = Some((0, 3));
        card.hint = (!armed).then(|| "Run and Reject work in a moment.".to_string());
        if !armed {
            card.arm(now + Duration::from_secs(1));
        }
        card
    };
    let (w, h) = (760, 680);
    for (name, armed, plan) in [("card", true, false), ("card-not-armed", false, false), ("card-plan-only", true, true)] {
        for (variant, theme, scale) in [("dark", Theme::default(), 1.0), ("light", Theme::of(LATTE), 1.0), ("dark-2x", Theme::default(), 2.0)] {
            let Some(mut text) = Text::for_test(14.0 * scale) else { return };
            let (mut host, now) = (MemoryHost::default(), Instant::now());
            let (pw, ph) = ((w as f32 * scale) as i32, (h as f32 * scale) as i32);
            let mut buf = vec![0u32; (pw * ph) as usize];
            let mut c = Canvas::new(&mut buf, pw, ph);
            c.reset_clip();
            c.fill(Rect::new(0, 0, pw, ph), theme.bg);
            let mut card = make(&theme, now, armed, plan);
            card.set_focused(&mut host, true);
            let mut ui = Ui { text: &mut text, theme: &theme, scale, now, glide: false };
            card.draw(&mut c, &mut ui, Rect::new(0, 0, pw, ph));
            std::fs::write(dir.join(format!("{name}-{variant}.ppm")), kvero_ui::window::ppm(&buf, pw as u32, ph as u32)).unwrap();
        }
    }
}

/// In a window too short for the card's body, the reason field and the grant switches lie under
/// the footer, hidden. A click on a button there presses the button: it neither focuses the
/// hidden field nor turns on a hidden switch, which the Run clicked next would carry as a grant.
/// Swept over window heights, as where the body is cut depends on them.
#[test]
fn a_click_on_a_button_over_a_hidden_switch_presses_the_button() {
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let mut problems = Vec::new();
    for h in (200..700).step_by(4) {
        let mut host = MemoryHost::default();
        let t0 = Instant::now();
        let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
        let mut c = Card::<char>::new("An MCP client asks to run on ACME ERP reporting replica", t0);
        c.facts.push(Fact { label: "From".into(), value: "/home/me/shop".into(), pill: None });
        let sql: String = (0..12).map(|i| format!("SELECT {i};\n")).collect();
        c.code = code_lines(&sql, &[], |_| Vec::new());
        c.code_label = "12 statements".into();
        // As the MCP request card (`state/mcp/card.rs`) words them.
        c.set_field("Reason if you reject: the client gets it as typed", "optional");
        c.add_toggle("Also allow read-only runs on ACME ERP reporting replica for this MCP session", false);
        c.add_toggle("Also allow read-only runs on ACME ERP reporting replica for 15 minutes", false);
        c.add_button("Reject", ButtonKind::Normal, true, 'x');
        c.add_button("Edit", ButtonKind::Normal, false, 'e');
        c.add_button("Run", ButtonKind::Primary, true, 'r');
        c.set_focused(&mut host, true);
        let w = 900;
        let mut buf = vec![0u32; (w * h) as usize];
        let mut canvas = Canvas::new(&mut buf, w, h);
        c.draw(&mut canvas, &mut ui, Rect::new(0, 0, w, h));
        ui.now = t0 + Duration::from_secs(1);
        let click = |c: &Card<char>, i: usize| {
            let r = c.button_rect(i).unwrap();
            Input::Press { x: r.x as f64 + r.w as f64 / 2.0, y: r.y as f64 + r.h as f64 / 2.0, button: MouseButton::Left, clicks: 1, mods: NONE }
        };
        let edit = c.handle(&mut ui, &mut host, &click(&c, 1));
        if edit != Reply::Action(CardAction::Pressed('e')) {
            let run = c.handle(&mut ui, &mut host, &click(&c, 2));
            problems.push(format!(
                "window {w}x{h}: Edit clicked gives {edit:?} (focus on a button: {:?}); Run clicked next gives {run:?} with the switches {:?}",
                c.focused_button(),
                [c.toggle(0), c.toggle(1)]
            ));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}
