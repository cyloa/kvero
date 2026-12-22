//! The activity bar (PLAN-AZURE-VIEW section 3): its views switch the sidebar's upper zone, a
//! click on the view that shows folds the sidebar away, its keys, its tooltip, the session, the
//! setting that hides the Azure view, and the two buttons at its foot.

use super::*;
use kvero::settings_form::SettingsForm;
use kvero::sidebar::View;
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::key_sheet::KeySheet;

/// The middle of the activity bar's button `i`, top down.
fn button(r: &Rig, i: i32) -> (i32, i32) {
    let a = r.layout().activity;
    (a.x + a.w / 2, a.y + a.w * i + a.w / 2)
}

/// The rows of the upper zone, down to the tab's header.
fn upper(r: &Rig) -> Vec<Row> {
    r.sidebar().rows.iter().take_while(|row| **row != Row::ThisTab).cloned().collect()
}

/// A click on the Azure view shows its rows in the upper zone, the tab's zone under them; a
/// click on it again folds the sidebar away, giving the editor its room, and another brings it
/// back as wide as it was. Connections comes back with its rows.
#[test]
fn a_view_shows_and_a_second_click_folds_the_sidebar() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a1", "Orders")).scripted() else { return };
    let l = *r.layout();
    assert_eq!((l.activity.x, l.sidebar.x), (0, l.activity.right()), "the bar left of the sidebar");
    assert_eq!(r.sidebar().view(), View::Connections);
    assert!(upper(&r).contains(&Row::Conn { id: "a1".into(), grouped: false }));
    let (x, y) = button(&r, 1);
    r.click(x, y, MouseButton::Left);
    assert_eq!(r.sidebar().view(), View::Azure);
    assert_eq!(upper(&r)[0], Row::Section(kvero::sidebar::Section::Azure));
    assert!(r.sidebar().rows.contains(&Row::ThisTab), "the tab's zone stays");
    r.click(x, y, MouseButton::Left);
    let folded = *r.layout();
    assert_eq!(folded.sidebar.w, 0);
    assert_eq!(folded.main.x, folded.activity.right(), "the main area takes the sidebar's room");
    r.click(x, y, MouseButton::Left);
    assert_eq!(r.layout().sidebar, l.sidebar);
    assert_eq!(r.sidebar().view(), View::Azure);
    let (x, y) = button(&r, 0);
    r.click(x, y, MouseButton::Left);
    assert_eq!(r.sidebar().view(), View::Connections);
    assert!(upper(&r).contains(&Row::Conn { id: "a1".into(), grouped: false }));
}

/// Ctrl+B folds the sidebar away and back; the keyboard leaves a sidebar that folds for the
/// editor, and F6 passes a folded sidebar by. Ctrl+Shift+M and Ctrl+Shift+B show their views
/// with the keyboard in the sidebar, bringing a folded one back.
#[test]
fn keys_fold_the_sidebar_and_show_the_views() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a1", "Orders")).scripted() else { return };
    r.focus(Focus::Sidebar);
    r.chord("b", M::CONTROL);
    assert_eq!(r.layout().sidebar.w, 0);
    assert_eq!(r.focused(), Focus::Editor);
    for _ in 0..4 {
        r.key(NamedKey::F6, NONE);
        assert_ne!(r.focused(), Focus::Sidebar);
    }
    r.chord("M", M::CONTROL | M::SHIFT);
    assert!(r.layout().sidebar.w > 0);
    assert_eq!((r.sidebar().view(), r.focused()), (View::Azure, Focus::Sidebar));
    r.focus(Focus::Editor);
    r.chord("B", M::CONTROL | M::SHIFT);
    assert_eq!((r.sidebar().view(), r.focused()), (View::Connections, Focus::Sidebar));
    r.chord("b", M::CONTROL);
    r.chord("b", M::CONTROL);
    assert!(r.layout().sidebar.w > 0);
}

/// Resting on a button names its view and its key.
#[test]
fn a_button_says_its_view_and_key() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let (x, y) = button(&r, 1);
    assert_eq!(r.rest_on(x, y).as_deref(), Some("Azure (Ctrl+Shift+M)"));
    let (x, y) = button(&r, 0);
    assert_eq!(r.rest_on(x, y).as_deref(), Some("Connections (Ctrl+Shift+B)"));
}

/// At its foot are the keys and the settings, apart from the views: a click opens each, and
/// resting on one names it and its key. A window too short for them has only the views.
#[test]
fn the_keys_and_the_settings_are_at_its_foot() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    let a = r.layout().activity;
    let foot = |up: i32| (a.x + a.w / 2, a.bottom() - a.w * up + a.w / 2);
    let ((kx, ky), (sx, sy)) = (foot(2), foot(1));
    assert_eq!(r.rest_on(kx, ky).as_deref(), Some("Keyboard shortcuts (Shift+F1)"));
    assert_eq!(r.rest_on(sx, sy).as_deref(), Some("Settings (Ctrl+,)"));
    r.click(kx, ky, MouseButton::Left);
    assert!(r.top::<KeySheet>().is_some());
    r.key(NamedKey::Escape, NONE);
    r.click(sx, sy, MouseButton::Left);
    assert!(r.top::<SettingsForm>().is_some());
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal() && r.layout().sidebar.w > 0, "neither folds the sidebar");
    // Between the views and the foot is nothing.
    let (x, y) = foot(4);
    assert_eq!(r.rest_on(x, y), None);
    r.resize(900, 150);
    let a = r.layout().activity;
    assert!(a.h < 4 * a.w, "{a:?}");
    r.click(a.x + a.w / 2, a.bottom() - a.w / 2, MouseButton::Left);
    assert!(r.no_modal());
}

/// The view that shows and a folded sidebar come back with the session.
#[test]
fn the_session_keeps_the_view_and_the_fold() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a1", "Orders")).scripted() else { return };
    r.chord("M", M::CONTROL | M::SHIFT);
    r.chord("b", M::CONTROL);
    assert!(r.session_due().is_some());
    r.save_session();
    let mut next = r.next_run();
    next.draw();
    assert_eq!(next.sidebar().view(), View::Azure);
    assert_eq!(next.layout().sidebar.w, 0);
    next.chord("b", M::CONTROL);
    assert_eq!(upper(&next)[0], Row::Section(kvero::sidebar::Section::Azure));
}

/// `[azure] view = false` hides the Azure view: with Connections the only one, the bar is not
/// drawn, the sidebar starts at the window's left, and the Azure view's key does nothing; a
/// session that showed it comes back on Connections.
#[test]
fn the_setting_hides_the_azure_view_and_the_bar() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a1", "Orders")).scripted() else { return };
    r.chord("M", M::CONTROL | M::SHIFT);
    r.save_session();
    let settings = Settings { azure_view: false, ..Settings::default() };
    let Some(mut r) = Rig::builder().folder(r.dir.clone()).settings(settings).scripted() else { return };
    let l = *r.layout();
    assert_eq!((l.activity, l.sidebar.x), (Rect::default(), 0));
    assert_eq!(r.sidebar().view(), View::Connections);
    r.chord("M", M::CONTROL | M::SHIFT);
    assert_eq!(r.sidebar().view(), View::Connections);
    // Folding still works without the bar.
    r.chord("b", M::CONTROL);
    assert_eq!((r.layout().sidebar.w, r.layout().main.x), (0, 0));
}

/// Folded away under the pointer, also in the middle of a drag, the sidebar takes nothing more:
/// its divider stays where it was, and no row lights where it lay.
#[test]
fn a_folded_sidebar_takes_no_pointer() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a1", "Orders")).scripted() else { return };
    let l = *r.layout();
    let (x, y) = (f64::from(l.sidebar.right()), f64::from(l.sidebar.h / 2));
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.chord("b", M::CONTROL);
    assert_eq!(r.layout().sidebar.w, 0);
    r.send(Input::PointerMove { x: x + 120.0, y });
    r.send(Input::Release { x: x + 120.0, y, button: MouseButton::Left });
    r.chord("b", M::CONTROL);
    assert_eq!(r.layout().sidebar, l.sidebar, "the drag ended with the fold");

    let row = Row::Conn { id: "a1".into(), grouped: false };
    let rr = r.sidebar().row_rect(&row).unwrap();
    let over = |i: i32| Input::PointerMove { x: f64::from(rr.x + 60 + i), y: f64::from(rr.y + rr.h / 2) };
    r.send(over(0));
    assert_eq!(r.sidebar().hovered(), Some(&row));
    r.chord("b", M::CONTROL);
    assert_eq!(r.sidebar().hovered(), None, "the pointer left it");
    r.send(over(1));
    assert_eq!(r.sidebar().hovered(), None, "nor is it over it where it lay");
}
