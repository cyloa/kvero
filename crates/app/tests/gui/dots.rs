//! The dot before a connection says one thing wherever it is drawn: filled while a tab has a
//! session on it, hollow while none has, and Local's always filled. Where one tab is meant, this
//! tab's header and the lists of tabs, it is about that tab's session.

use kvero::upload::UploadPick;
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::palette::PaletteItem;

use super::*;

/// Two production connections, whose dots are red.
fn two() -> String {
    format!("{}{}", sqlite_conn("a", "Orders", "a.sqlite", "env = \"prod\""), sqlite_conn("b", "Billing", "b.sqlite", "env = \"prod\""))
}

/// Whether the dot at the left of `row` is filled: its middle has the ink of its rim. The
/// widest run of the ink along the row's middle line, from its left edge on, is the dot or the
/// left side of the ring.
fn filled(r: &Rig, row: Rect, ink: u32) -> bool {
    let line = |y: i32| (row.x..row.x + 24).map(|x| r.buf[(y as u32 * r.w + x as u32) as usize]).collect::<Vec<_>>();
    let best = (row.y..row.bottom()).map(|y| line(y).split(|p| *p != ink).map(<[u32]>::len).max().unwrap_or(0)).max().unwrap_or(0);
    let any = (row.y..row.bottom()).any(|y| line(y).contains(&ink));
    assert!(any, "a dot in {ink:06x} shows in {row:?}");
    // The dot is 7 wide, the ring's top 3 to 5.
    let inner = (row.y..row.bottom()).filter(|&y| line(y).split(|p| *p != ink).any(|run| run.len() >= 5)).count();
    best >= 5 && inner >= 3
}

fn item(items: &[PaletteItem], text: &str) -> PaletteItem {
    items.iter().find(|i| i.text == text).unwrap_or_else(|| panic!("no {text} in {items:?}")).clone()
}

/// The list, this tab's header, the switcher and the tab finder agree while a tab connects and
/// after its session is lost; a session of another tab fills the list's dot, not this tab's.
#[test]
fn a_dot_is_filled_while_there_is_a_session() {
    let Some(mut r) = Rig::builder().connections(&two()).scripted() else { return };
    let red = Theme::default().prod.env;
    let row = |r: &Rig| r.sidebar().row_rect(&Row::Conn { id: "a".into(), grouped: false }).unwrap();
    // The header's second line.
    let header = |r: &Rig| {
        let h = r.sidebar().row_rect(&Row::ThisTab).unwrap();
        Rect::new(h.x, h.y + h.h / 2, h.w, h.h / 2)
    };
    let switcher = |r: &mut Rig| {
        r.chord("p", M::CONTROL);
        let items: Vec<PaletteItem> = r.modal::<Palette>().results().map(|(i, _)| i.clone()).collect();
        r.key(NamedKey::Escape, NONE);
        ["Orders", "Billing", "Local"].map(|n| !item(&items, n).hollow)
    };
    r.focus(Focus::Editor);
    assert_eq!((filled(&r, row(&r), red), filled(&r, header(&r), red)), (false, false), "no session yet");
    assert_eq!(switcher(&mut r), [false, false, true], "Local needs none");

    let tab = r.tab_id();
    r.set_sql("SELECT 1 AS n");
    r.key(NamedKey::Enter, M::CONTROL);
    r.start(tab).one_row(&mut r, true);
    assert_eq!((filled(&r, row(&r), red), filled(&r, header(&r), red)), (true, true), "connected");
    assert_eq!(switcher(&mut r), [true, false, true]);

    // A second tab on it, without a session of its own.
    r.chord("t", M::CONTROL);
    assert_eq!(r.tab().connection().id, "a");
    assert_eq!((filled(&r, row(&r), red), filled(&r, header(&r), red)), (true, false), "the first tab's session says nothing about this one");
    r.chord("O", M::CONTROL | M::SHIFT);
    let hollow: Vec<bool> = r.modal::<kvero::state::TabFinder>().palette.results().map(|(i, _)| i.hollow).collect();
    assert_eq!(hollow, [false, true]);
    r.key(NamedKey::Escape, NONE);

    r.chord("1", M::CONTROL);
    r.tab_state(tab, TabState::Disconnected);
    r.draw();
    assert_eq!((filled(&r, row(&r), red), filled(&r, header(&r), red)), (false, false), "lost");
    assert_eq!(switcher(&mut r), [false, false, true]);
}

/// The list of tabs an upload goes to has the same dots.
#[test]
fn the_upload_s_targets_have_them_too() {
    let Some(mut r) = Rig::builder().connections(&two()).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("SELECT 1");
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    r.run_to_end("SELECT 1 AS id");
    r.chord("L", M::CONTROL | M::SHIFT);
    let items: Vec<PaletteItem> = r.modal::<UploadPick>().palette.results().map(|(i, _)| i.clone()).collect();
    assert_eq!(["Orders", "Billing"].map(|n| !item(&items, n).hollow), [true, false], "{items:?}");
}
