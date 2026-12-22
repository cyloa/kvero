//! The form driven by synthetic keys and clicks: the Tab order, the kinds of field, typed
//! choices, groups and columns, the container's stops and the request card's switches.

use super::*;
use crate::text::Text;
use crate::theme::Theme;
use crate::widgets::MemoryHost;
use crate::window::{Ime, ModifiersState};
use std::time::Instant;

const NONE: ModifiersState = ModifiersState::empty();

/// Draws the form into `r` as a container does: the fields, the buttons in a footer under
/// them, and an open choice over everything.
fn draw<B: Copy>(f: &mut Form<B>, c: &mut Canvas, ui: &mut Ui, r: Rect) {
    let h = f.draw_fields(c, ui, r);
    f.draw_buttons(c, ui, Rect::new(r.x, r.y + h + ui.px(GROUP_GAP), r.w, ui.px(CONTROL.least)), |_| true);
    f.draw_menu(c, ui);
}

/// Tab goes through fields and buttons and back; the focused text field has the input
/// method; numbers take digits only; choices step and open; checkboxes toggle; Enter presses
/// the default button.
#[test]
fn tab_order_kinds_and_buttons() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut f = Form::new();
    let name = f.add_text("Name", "ACME ERP prod");
    let engine = f.add_choice("Engine", &["MSSQL", "MySQL", "PostgreSQL", "SQLite"], 0);
    let port = f.add_number("Port", Some(1433));
    let pass = f.add_password("Password");
    let ro = f.add_checkbox("Read only", false);
    f.add_button("Cancel", ButtonKind::Normal, 0);
    f.add_button("Save", ButtonKind::Primary, 1);
    f.set_focused(&mut host, true);
    assert!(host.ime_allowed, "the first field is a text field");
    let mut buf = vec![0u32; 600 * 500];
    let mut c = Canvas::new(&mut buf, 600, 500);
    draw(&mut f, &mut c, &mut ui, Rect::new(10, 10, 500, 480));
    let tab = |f: &mut Form<i32>, ui: &mut Ui, host: &mut MemoryHost, mods| f.handle(ui, host, &Input::named(NamedKey::Tab, mods));
    tab(&mut f, &mut ui, &mut host, NONE);
    assert_eq!(f.focused_field(), Some(engine));
    assert!(!host.ime_allowed, "a choice takes no text");
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowRight, NONE)), Reply::Action(FormAction::Changed(engine)));
    assert_eq!(f.value(engine), "MySQL");
    // Space opens the options; Down and Enter pick one.
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Space, NONE));
    draw(&mut f, &mut c, &mut ui, Rect::new(10, 10, 500, 480));
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::ArrowDown, NONE));
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(FormAction::Changed(engine)));
    assert_eq!(f.value(engine), "PostgreSQL");
    tab(&mut f, &mut ui, &mut host, NONE);
    assert_eq!(f.focused_field(), Some(port));
    assert!(host.ime_allowed);
    // Typing replaces the selected number; letters do nothing; a pasted word does nothing.
    for ch in ["5", "4", "x", "3", "2"] {
        f.handle(&mut ui, &mut host, &Input::typed(ch));
    }
    assert_eq!(f.number(port), Some(5432));
    host.clipboard = Some("abc".into());
    f.handle(&mut ui, &mut host, &Input::chord("v", ModifiersState::CONTROL));
    assert_eq!(f.value(port), "5432");
    tab(&mut f, &mut ui, &mut host, NONE);
    f.handle(&mut ui, &mut host, &Input::typed("s"));
    assert_eq!(f.value(pass), "s");
    tab(&mut f, &mut ui, &mut host, NONE);
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Space, NONE)), Reply::Action(FormAction::Changed(ro)));
    assert!(f.checked(ro));
    // On to the buttons, round to the first field, and back with Shift+Tab.
    tab(&mut f, &mut ui, &mut host, NONE);
    tab(&mut f, &mut ui, &mut host, NONE);
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(FormAction::Pressed(1)));
    tab(&mut f, &mut ui, &mut host, NONE);
    assert_eq!(f.focused_field(), Some(name));
    tab(&mut f, &mut ui, &mut host, ModifiersState::SHIFT);
    assert_eq!(f.focused_field(), None);
    // Enter in a field presses the default button; Esc cancels.
    f.focus_field(&mut host, name);
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(FormAction::Pressed(1)));
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Escape, NONE)), Reply::Action(FormAction::Cancel));
    // A click on a checkbox toggles it; on a button presses it.
    draw(&mut f, &mut c, &mut ui, Rect::new(10, 10, 500, 480));
    let b = f.slots[ro].control;
    let press = |x: i32, y: i32| Input::Press { x: x as f64, y: y as f64, button: MouseButton::Left, clicks: 1, mods: NONE };
    f.handle(&mut ui, &mut host, &press(b.x + 5, b.y + b.h / 2));
    assert!(!f.checked(ro));
    let br = f.buttons.rect(0).unwrap();
    assert_eq!(f.handle(&mut ui, &mut host, &press(br.x + 5, br.y + 5)), Reply::Action(FormAction::Pressed(0)));
}

/// While the input method composes in a field, Tab, Enter and Esc are its own: the form
/// neither moves on, nor presses a button, nor cancels. A typed choice gives back values.
#[test]
fn composing_keeps_the_keys_and_choices_are_typed() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut f: Form<char> = Form::new();
    let name = f.add_text("Name", "");
    let kind = f.add_enum("Kind", &[(10u8, "ten"), (20, "twenty")], &20);
    f.add_button("Save", ButtonKind::Primary, 's');
    f.set_focused(&mut host, true);
    f.handle(&mut ui, &mut host, &Input::Ime(Ime::Preedit("にほ".into(), None)));
    for k in [NamedKey::Tab, NamedKey::Enter, NamedKey::Escape] {
        assert_eq!(f.handle(&mut ui, &mut host, &Input::named(k, NONE)), Reply::Handled, "{k:?}");
    }
    assert_eq!(f.focused_field(), Some(name));
    assert_eq!(f.get(&kind), 20);
    f.set(&kind, &10);
    assert_eq!((f.get(&kind), f.value(kind.field())), (10, "ten".to_string()));
}

/// Two columns in titled groups: fields fill a row left to right, a wide one takes a row of
/// its own, a field beside another shares its cell, and a button beside a field sits at the
/// cell's right and comes next on Tab. Messages wrap within their cell. Ctrl+Enter presses
/// the default button, which a form of buttons only starts on.
#[test]
fn groups_columns_and_sides() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut f: Form<char> = Form::new();
    f.set_columns(2);
    f.group("Connection");
    let engine = f.add_choice("Engine", &["MSSQL", "SQLite"], 0);
    let env = f.add_choice("Environment", &["None", "prod"], 1);
    f.group("Server");
    let host_f = f.add_text("Host and port", "db");
    let port = f.add_number("Port", Some(5432));
    f.beside(port, 72.0);
    let db = f.add_text("Database", "");
    let path = f.add_text("File", "");
    f.wide(path);
    let ssh = f.add_choice("SSH", &["None"], 0);
    f.add_side_button(ssh, "SSH profile…", 'p');
    f.set_message(db, Some("a long note that wraps over more than one line in a column this narrow, as notes do"), false);
    let test = f.add_button_left("Test", ButtonKind::Normal, 't');
    f.add_button("Cancel", ButtonKind::Normal, 'c');
    let save = f.add_button("Save", ButtonKind::Primary, 's');
    assert_eq!((test, save), (0, 2));
    let mut buf = vec![0u32; 700 * 600];
    let mut c = Canvas::new(&mut buf, 700, 600);
    let h = f.draw_fields(&mut c, &mut ui, Rect::new(20, 20, 600, 560));
    let s = |i: usize| f.slots[i].control;
    assert_eq!(s(engine).y, s(env).y, "one row");
    assert!(s(env).x > s(engine).right());
    assert_eq!((s(host_f).y, s(port).y, s(port).w), (s(db).y, s(db).y, 72), "host and port in one cell");
    assert!(s(port).right() <= s(db).x && s(host_f).right() < s(port).x);
    assert!(s(path).y > s(db).bottom() && s(path).w == 600, "a wide field takes the row");
    assert!(f.slots[db].message.len() > 1, "the note wraps in its cell");
    assert_eq!(f.sides[0].rect.right(), 20 + (600 - 16) / 2, "at the right of its cell");
    assert!(f.sides[0].rect.x > s(ssh).right());
    assert_eq!(f.titles.len(), 2);
    assert_eq!(f.fields_height(&mut ui, 600), h);
    f.set_focused(&mut host, true);
    f.focus_field(&mut host, ssh);
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(f.focused_button(), Some("SSH profile…"));
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(FormAction::Pressed('p')));
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(f.focused_button(), Some("Test"));
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Action(FormAction::Pressed('s')));

    let mut q: Form<char> = Form::new();
    q.add_button_left("Trust", ButtonKind::Normal, 't');
    let cancel = q.add_button("Cancel", ButtonKind::Normal, 'c');
    q.set_default(cancel);
    q.set_focused(&mut host, true);
    assert_eq!(q.focused_button(), Some("Cancel"));
    assert_eq!(q.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Action(FormAction::Pressed('c')));
}

/// The container's stops come first in the Tab order and take no keys of the form's but
/// Tab; a form can start on a button that is not its default; a compact form stacks its
/// checkboxes, and with a quiet Enter a field presses nothing while the run key still does.
#[test]
fn outer_stops_a_start_button_and_switches() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut q: Form<char> = Form::new();
    q.set_outer(2);
    q.add_button("Cancel", ButtonKind::Normal, 'c');
    q.add_button("Go", ButtonKind::Primary, 'g');
    q.focus_button(0);
    q.set_focused(&mut host, true);
    assert_eq!(q.focused_button(), Some("Cancel"), "not the default one");
    q.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    q.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(q.focused_outer(), Some(0), "round to the container's first stop");
    assert_eq!(q.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Ignored, "the container's to act on");
    q.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, ModifiersState::SHIFT));
    assert_eq!(q.focused_button(), Some("Go"));

    let mut f: Form<char> = Form::new();
    f.set_compact();
    f.set_quiet_enter();
    let reason = f.add_text("Reason", "");
    let a = f.add_checkbox("One", false);
    let b = f.add_checkbox("Two", false);
    f.add_button("Run", ButtonKind::Primary, 'r');
    let mut buf = vec![0u32; 600 * 300];
    let mut c = Canvas::new(&mut buf, 600, 300);
    f.draw_fields(&mut c, &mut ui, Rect::new(0, 0, 500, 300));
    let s = |i: usize| f.slots[i].control;
    assert_eq!(s(a).y, s(reason).bottom() + ui.px(GAP));
    assert_eq!(s(b).y, s(a).bottom(), "switches stack");
    f.set_focused(&mut host, true);
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, NONE)), Reply::Handled);
    assert_eq!(f.handle(&mut ui, &mut host, &Input::named(NamedKey::Enter, ModifiersState::CONTROL)), Reply::Action(FormAction::Pressed('r')));
    let shifted = Input::named(NamedKey::Enter, ModifiersState::CONTROL | ModifiersState::SHIFT);
    assert_eq!(f.handle(&mut ui, &mut host, &shifted), Reply::Handled, "only the run key");
}

/// Where the keyboard is, as a container that scrolls asks it: a field's cell from its label to
/// its message, a button beside a field, nothing for a button of the footer. With the fields
/// shown only in a view, one outside it takes no press and no hover, and the press goes to what
/// is there (a button of the footer, drawn over the field).
#[test]
fn the_focus_span_and_fields_out_of_view() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut f: Form<char> = Form::new();
    let name = f.add_text("Name", "");
    let ssh = f.add_choice("SSH", &["None", "acme-jump"], 0);
    f.add_side_button(ssh, "SSH profile…", 'p');
    let file = f.add_text("File", "");
    f.set_message(file, Some("a message long enough to wrap onto a second line under the field it is about"), false);
    f.add_button("Save", ButtonKind::Primary, 's');
    f.set_focused(&mut host, true);
    let mut buf = vec![0u32; 400 * 400];
    let mut c = Canvas::new(&mut buf, 400, 400);
    f.draw_fields(&mut c, &mut ui, Rect::new(10, 10, 300, 380));
    let s = |f: &Form<char>, i: usize| f.slots[i].clone();
    assert_eq!(f.focus_span(), Some((10, s(&f, name).control.bottom())), "from the label down");
    f.focus_field(&mut host, file);
    let (top, bottom) = f.focus_span().unwrap();
    assert_eq!(top, s(&f, file).label.unwrap().1);
    assert!(bottom >= s(&f, file).message_at.1 + 2 * ui.line_h(Face::Small), "down past both lines of the message");
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, ModifiersState::SHIFT));
    assert_eq!(f.focus_span(), Some((f.sides[0].rect.y, f.sides[0].rect.bottom())));
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    f.handle(&mut ui, &mut host, &Input::named(NamedKey::Tab, NONE));
    assert_eq!(f.focused_button(), Some("Save"));
    assert_eq!(f.focus_span(), None);

    // The view ends above the SSH choice: it and the file take no press, the name does.
    f.set_view(Some(Rect::new(0, 0, 400, s(&f, ssh).control.y - 2)));
    let press = |r: Rect| Input::Press { x: r.x as f64 + 4.0, y: r.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE };
    let at_ssh = press(s(&f, ssh).control);
    assert_eq!(
        f.handle(&mut ui, &mut host, &Input::PointerMove { x: (s(&f, ssh).control.x + 4) as f64, y: (s(&f, ssh).control.y + 4) as f64 }),
        Reply::Handled
    );
    assert_eq!(f.hover, None);
    assert_eq!(f.handle(&mut ui, &mut host, &at_ssh), Reply::Ignored);
    assert_eq!(f.handle(&mut ui, &mut host, &press(f.sides[0].rect)), Reply::Ignored, "nor the button beside it");
    assert_eq!(f.focused_button(), Some("Save"), "the keyboard stays");
    // A button of the footer drawn over the file field takes the press there.
    f.draw_buttons(&mut c, &mut ui, s(&f, file).control, |_| true);
    assert_eq!(f.handle(&mut ui, &mut host, &press(f.button_rect(0).unwrap())), Reply::Action(FormAction::Pressed('s')));
    f.handle(&mut ui, &mut host, &press(s(&f, name).control));
    assert_eq!(f.focused_field(), Some(name));
    f.set_view(None);
    f.handle(&mut ui, &mut host, &at_ssh);
    assert_eq!(f.focused_field(), Some(ssh), "everywhere without a view");
}

/// A switch, a choice and a button beside a field take no key while the container's view does not
/// show them whole: the key only asks for a new frame, in which the container scrolls them into
/// view. In view they act, what is typed goes into a text field anywhere, and Tab moves on.
#[test]
fn a_key_sets_nothing_out_of_view() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: true };
    let mut f: Form<char> = Form::new();
    let name = f.add_text("Name", "");
    let allow = f.add_checkbox("Allow", false);
    let kind = f.add_choice("Kind", &["one", "two", "three"], 0);
    f.add_side_button(kind, "More…", 'm');
    f.add_button("Save", ButtonKind::Primary, 's');
    f.set_focused(&mut host, true);
    let mut buf = vec![0u32; 400 * 400];
    let mut c = Canvas::new(&mut buf, 400, 400);
    f.draw_fields(&mut c, &mut ui, Rect::new(10, 10, 300, 380));
    let key = |k| Input::named(k, NONE);
    let (switch, choice, side) = (f.slots[allow].control, f.slots[kind].control, f.sides[0].rect);

    // The view starts a pixel under the top of the control.
    let cut = |r: Rect| Some(Rect::new(0, r.y + 1, 400, r.h + 20));
    f.set_view(cut(switch));
    f.handle(&mut ui, &mut host, &Input::typed("x"));
    assert_eq!(f.value(name), "x", "typed text goes in, and shows as the field comes into view");
    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Space)), Reply::Redraw);
    assert!(!f.checked(allow));
    f.set_view(Some(switch));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Space)), Reply::Action(FormAction::Changed(allow)));
    assert!(f.checked(allow));

    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    f.set_view(cut(choice));
    for k in [NamedKey::ArrowRight, NamedKey::ArrowDown, NamedKey::ArrowLeft, NamedKey::ArrowUp, NamedKey::Space] {
        assert_eq!(f.handle(&mut ui, &mut host, &key(k)), Reply::Redraw, "{k:?}");
    }
    assert!(f.choice(kind) == 0 && !f.choice_open());
    f.set_view(Some(choice));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::ArrowRight)), Reply::Action(FormAction::Changed(kind)));

    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    f.set_view(cut(side));
    for k in [NamedKey::Enter, NamedKey::Space] {
        assert_eq!(f.handle(&mut ui, &mut host, &key(k)), Reply::Redraw, "{k:?}");
    }
    // A view lower than the button shows as much of it as there can be.
    f.set_view(Some(Rect::new(0, side.y + 2, 400, side.h / 2)));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Enter)), Reply::Action(FormAction::Pressed('m')));
    // The footer's buttons are never in the view, and always show.
    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Enter)), Reply::Action(FormAction::Pressed('s')));
}

/// A form that arms: until it is armed a button that waits presses nothing (Enter, Space or a
/// click), the run key presses nothing whichever button it would, and a button that does not
/// wait acts at once; a click on a button leaves the focus where it was. Drawn waiting, it asks
/// to be drawn again once armed, and then every button acts. A form that never arms is armed
/// from the start, and a click takes the focus to the button.
#[test]
fn buttons_wait_until_the_form_is_armed() {
    let (Some(mut text), theme, mut host) = (Text::for_test(14.0), Theme::default(), MemoryHost::default()) else { return };
    let t0 = Instant::now();
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: t0, glide: true };
    let mut buf = vec![0u32; 400 * 100];
    let mut c = Canvas::new(&mut buf, 400, 100);
    let footer = Rect::new(0, 0, 400, 100);
    let click = |r: Option<Rect>| {
        let r = r.unwrap();
        Input::Press { x: r.x as f64 + 4.0, y: r.y as f64 + 4.0, button: MouseButton::Left, clicks: 1, mods: NONE }
    };
    let ctrl_enter = Input::named(NamedKey::Enter, ModifiersState::CONTROL);
    let key = |k| Input::named(k, NONE);

    let mut f: Form<char> = Form::new();
    let cancel = f.add_button("Cancel", ButtonKind::Normal, 'c');
    let run = f.add_button("Run", ButtonKind::Primary, 'r');
    f.set_waits(run);
    f.focus_button(cancel);
    f.arm(t0 + std::time::Duration::from_secs(1));
    f.set_focused(&mut host, true);
    f.draw_buttons(&mut c, &mut ui, footer, |_| true);
    assert_eq!(f.arming_at(t0), Some(t0 + std::time::Duration::from_secs(1)));
    assert!(!f.armed(t0) && !f.armed_since_drawn(t0), "drawn as it is");
    assert_eq!(f.handle(&mut ui, &mut host, &ctrl_enter), Reply::Handled, "the run key waits");
    assert_eq!(f.handle(&mut ui, &mut host, &click(f.button_rect(run))), Reply::Handled, "so does a click on a button that waits");
    assert_eq!(f.focused_button(), Some("Cancel"), "and the focus stays");
    assert_eq!(f.handle(&mut ui, &mut host, &click(f.button_rect(cancel))), Reply::Action(FormAction::Pressed('c')), "Cancel does not wait");
    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    assert_eq!(f.focused_button(), Some("Run"));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Enter)), Reply::Handled);
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Space)), Reply::Handled);
    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    assert_eq!(f.handle(&mut ui, &mut host, &click(f.button_rect(run))), Reply::Handled);
    assert_eq!(f.focused_button(), Some("Cancel"), "a click leaves the focus off the button it presses");
    ui.now = t0 + std::time::Duration::from_secs(1);
    assert_eq!(f.arming_at(ui.now), None);
    assert!(f.armed_since_drawn(ui.now), "drawn waiting, armed now: to be drawn again");
    f.draw_buttons(&mut c, &mut ui, footer, |_| true);
    assert!(!f.armed_since_drawn(ui.now));
    assert_eq!(f.handle(&mut ui, &mut host, &ctrl_enter), Reply::Action(FormAction::Pressed('r')));
    assert_eq!(f.handle(&mut ui, &mut host, &click(f.button_rect(run))), Reply::Action(FormAction::Pressed('r')));
    assert_eq!(f.focused_button(), Some("Cancel"));
    f.handle(&mut ui, &mut host, &key(NamedKey::Tab));
    assert_eq!(f.handle(&mut ui, &mut host, &key(NamedKey::Enter)), Reply::Action(FormAction::Pressed('r')));

    let mut g: Form<char> = Form::new();
    let cancel = g.add_button("Cancel", ButtonKind::Normal, 'c');
    let run = g.add_button("Run", ButtonKind::Primary, 'r');
    g.set_waits(run);
    g.focus_button(cancel);
    g.set_focused(&mut host, true);
    ui.now = t0;
    g.draw_buttons(&mut c, &mut ui, footer, |_| true);
    assert!(g.armed(t0) && g.arming_at(t0).is_none() && !g.armed_since_drawn(t0));
    assert_eq!(g.handle(&mut ui, &mut host, &click(g.button_rect(run))), Reply::Action(FormAction::Pressed('r')));
    assert_eq!(g.focused_button(), Some("Run"), "the click took the focus");
}
