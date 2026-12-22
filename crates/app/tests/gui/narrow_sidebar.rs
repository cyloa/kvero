//! The sidebar at its narrowest, in the smallest window: a name comes before what stands beside
//! it. The engine, the tab mark, the environment and how much a pin holds leave it their room.

use kvero_ui::canvas::Rect;

use super::*;

const NARROW: (u32, u32) = (480, 900);

fn conn(name: &str, engine: &str, more: &str) -> String {
    format!("[[connection]]\nid = \"a\"\nname = \"{name}\"\nengine = \"{engine}\"\nhost = \"db\"\nuser = \"u\"\n{more}\n")
}

fn row() -> Row {
    Row::Conn { id: "a".into(), grouped: false }
}

fn rig(connections: &str, (w, h): (u32, u32)) -> Option<Rig> {
    Rig::builder().connections(connections).window(w, h).scripted()
}

/// The pixels of the rectangle `at` as they stand.
fn pixels(r: &Rig, at: Rect) -> Vec<u32> {
    (at.y..at.bottom()).flat_map(|y| (at.x..at.right()).map(move |x| (x, y))).map(|(x, y)| r.buf[(y as u32 * r.w + x as u32) as usize]).collect()
}

fn rect(r: &Rig, row: &Row) -> Rect {
    r.sidebar().row_rect(row).unwrap_or_else(|| panic!("{row:?} shows"))
}

/// The start of `row`, as wide as the name "Shop" reaches: under This tab that of the line that
/// has it.
fn start(r: &Rig, row: &Row) -> Vec<u32> {
    let at = rect(r, row);
    let from = if *row == Row::ThisTab { at.h * 3 / 5 } else { 0 };
    pixels(r, Rect::new(at.x, at.y + from, 60, at.h - from))
}

/// The engine leaves the row to the connection's name where the two have no room, in the list and
/// under This tab: two engines draw the same there. A wide sidebar tells them.
#[test]
fn the_engine_gives_way() {
    for name in ["Shop", "Archive of the reports"] {
        for (window, same) in [((480, 300), true), (NARROW, true), ((1280, 900), false)] {
            let (Some(pg), Some(my)) = (rig(&conn(name, "postgres", ""), window), rig(&conn(name, "mysql", ""), window)) else { return };
            assert_eq!(pixels(&pg, rect(&pg, &row())) == pixels(&my, rect(&my, &row())), same, "{name} at {window:?}");
            if window.1 == 900 {
                assert_eq!(pixels(&pg, rect(&pg, &Row::ThisTab)) == pixels(&my, rect(&my, &Row::ThisTab)), same, "This tab: {name} at {window:?}");
            }
        }
    }
}

/// A short name is whole in the smallest window, as in a wide one: neither the tab mark nor the
/// environment takes its room. Under the pointer the row has its two buttons.
#[test]
fn a_short_name_is_whole() {
    let list = conn("Shop", "postgres", "env = \"prod\"");
    let Some(wide) = rig(&list, (1280, 900)) else { return };
    for window in [(480, 300), NARROW] {
        let Some(mut r) = rig(&list, window) else { return };
        assert!(start(&r, &row()) == start(&wide, &row()), "in the list at {window:?}");
        if window == NARROW {
            assert!(start(&r, &Row::ThisTab) == start(&wide, &Row::ThisTab), "under This tab");
        }
        let at = rect(&r, &row());
        r.rest_on(at.x + 30, at.y + at.h / 2);
        let [here, new_tab] = r.sidebar().row_buttons(&row()).expect("the buttons under the pointer");
        assert!(here.right() <= new_tab.x && new_tab.right() <= r.layout().sidebar.right());
        r.click(new_tab.x + new_tab.w / 2, new_tab.y + new_tab.h / 2, MouseButton::Left);
        assert_eq!(r.tabs().len(), 2);
    }
}

/// The row under the cursor keeps its name too: its buttons wait for the pointer where the two
/// have no room.
#[test]
fn the_cursors_row_keeps_its_name() {
    for (window, buttons) in [((480, 300), false), ((1280, 900), true)] {
        let Some(mut r) = rig(&conn("Shop", "postgres", ""), window) else { return };
        r.sidebar_select(row());
        r.draw();
        assert_eq!(r.sidebar().row_buttons(&row()).is_some(), buttons, "{window:?}");
    }
}

/// A pin's name has the row where half of it would be next to nothing: its start reads as in a
/// wide sidebar, and how many rows it holds is left out.
#[test]
fn a_pins_name_comes_first() {
    let pin = |rows| PinInfo {
        name: "customers_2019".into(),
        connection: "a".into(),
        connection_name: "Shop".into(),
        sql: "SELECT 1".into(),
        rows,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    let list = conn("Shop", "postgres", "");
    let at = Row::Pin("customers_2019".into());
    let start = |r: &Rig| {
        let row = rect(r, &at);
        pixels(r, Rect::new(row.x, row.y, 58, row.h / 2))
    };
    let mut starts = Vec::new();
    for (window, same) in [(NARROW, true), ((1280, 900), false)] {
        let (Some(mut few), Some(mut many)) = (rig(&list, window), rig(&list, window)) else { return };
        few.event(Event::Pins(vec![pin(3)]));
        many.event(Event::Pins(vec![pin(12_345)]));
        assert_eq!(pixels(&few, rect(&few, &at)) == pixels(&many, rect(&many, &at)), same, "{window:?}");
        starts.push(start(&many));
    }
    assert!(starts[0] == starts[1], "the first letters of its name");
}
