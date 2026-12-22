//! Text on a lit row, measured in the pixels drawn: the contrast of its strongest pixel with the
//! fill under it. The sidebar's connections and the schema's error, the palettes, a menu and the
//! grid, in the built-in themes and an odd one.

use std::collections::HashSet;

use super::*;
use kvero_ui::canvas::Rect;
use kvero_ui::theme::contrast;

/// Mid-grey, with an accent hardly apart from it.
const ODD: &str = "background = \"#6a6a72\"\nforeground = \"#d0d0d0\"\naccent = \"#8a8a50\"\nred = \"#b04040\"\n";
const SCALE: f32 = 2.0;
const SHOP: &str = "[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n";

fn themes() -> [(&'static str, Theme); 3] {
    [("dark", Theme::default()), ("light", Theme::of(LATTE)), ("odd", Theme::of(ODD))]
}

/// The contrast with `fill` of each piece of text on the band of that colour in `part` of the
/// window, by the line and from left to right: pieces are apart by at least the room between two columns.
fn pieces(r: &Rig, part: Rect, fill: u32) -> Vec<f64> {
    let w = r.w as usize;
    let at = |x: usize, y: usize| r.buf[y * w + x] & 0xffffff;
    let (rows, cols) = (part.y as usize..part.bottom() as usize, part.x as usize..part.right() as usize);
    let on: Vec<(usize, usize)> = rows.flat_map(|y| cols.clone().map(move |x| (x, y))).filter(|&(x, y)| at(x, y) == fill).collect();
    assert!(!on.is_empty(), "nothing is lit with #{fill:06x}");
    let span = |f: fn(&(usize, usize)) -> usize| (on.iter().map(f).min().unwrap(), on.iter().map(f).max().unwrap());
    // Short of the band's round corners.
    let round = (6.0 * SCALE) as usize;
    let ((x0, x1), (y0, y1)) = (span(|p| p.0), span(|p| p.1));
    let (x0, x1) = (x0 + round, x1 - round);
    let gap = (9.0 * SCALE) as usize;
    let mut out = Vec::new();
    let mut y = y0;
    while y <= y1 {
        let lines = (y..=y1).take_while(|&y| (x0..=x1).any(|x| at(x, y) != fill)).count();
        if lines == 0 {
            y += 1;
            continue;
        }
        let ink = |x: usize| (y..y + lines).map(|y| contrast(at(x, y), fill)).fold(1.0, f64::max);
        let (mut best, mut blank) = (1.0, 0);
        for x in x0..=x1 {
            let c = ink(x);
            blank = if c > 1.0 { 0 } else { blank + 1 };
            best = f64::max(best, c);
            if best > 1.0 && (blank == gap || x == x1) {
                out.push(best);
                best = 1.0;
            }
        }
        y += lines;
    }
    out
}

/// Every piece reads at 4.5:1, less what the smoothing of the letters' edges takes from the
/// thin strokes of the small faces.
fn reads(r: &Rig, fill: u32, least: usize, what: &str) {
    reads_in(r, Rect::new(0, 0, r.w as i32, r.h as i32), fill, least, what);
}

fn reads_in(r: &Rig, part: Rect, fill: u32, least: usize, what: &str) {
    let p = pieces(r, part, fill);
    assert!(p.len() >= least, "{what}: {p:.2?}");
    assert!(p.iter().all(|&c| c >= 4.4), "{what}: {p:.2?}");
}

/// The schema's error and "F5 tries again" on the selected row, which measured 2.8 to 4.2.
#[test]
fn a_schema_error_reads_on_the_selected_row() {
    for (name, theme) in themes() {
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme.clone(), SCALE).scripted() else { return };
        r.focus(Focus::Sidebar);
        r.key(NamedKey::Tab, NONE);
        r.key(NamedKey::Enter, NONE);
        let request = r.schema_requests("pg").pop().expect("Enter asks for the schema");
        r.event(Event::Schema { connection: "pg".into(), request, result: Err(DbError::new(Stage::Tcp, "connection refused")) });
        r.snap(&format!("contrast-schema-{name}"));
        reads(&r, theme.sel, 2, name);
    }
}

/// The cursor's row of the sidebar's connections and of the schema's tree, and the row under the
/// pointer.
#[test]
fn a_lit_row_of_the_sidebar_reads() {
    for (name, theme) in themes() {
        let two = format!("{SHOP}\n{}", SHOP.replace("\"pg\"", "\"pg2\"").replace("Shop", "Other"));
        let Some(mut r) = Rig::builder().connections(&two).theme(theme.clone(), SCALE).scripted() else { return };
        // The active tab's connection, on the neutral band: its name with the tab mark, and its
        // engine. The band is under the first header; the lines between the panes have its colour.
        let side = r.layout().sidebar;
        reads_in(&r, Rect::new(side.x, side.y, side.w - 4, (60.0 * SCALE) as i32), theme.sel_blur, 2, name);
        r.focus(Focus::Sidebar);
        for row in 0..4 {
            r.key(NamedKey::ArrowDown, NONE);
            reads(&r, theme.sel, 1, &format!("{name}, row {row}"));
        }
        r.snap(&format!("contrast-sidebar-{name}"));
    }
}

/// The switcher's lit row has the name, the engine and where it is; the letters found are in the
/// accent.
#[test]
fn a_lit_row_of_a_palette_reads() {
    for (name, theme) in themes() {
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme.clone(), SCALE).scripted() else { return };
        r.chord("k", M::CONTROL);
        assert!(r.top::<Palette>().is_some(), "the switcher is open");
        r.type_text("sh");
        reads(&r, theme.sel, 3, name);
        r.snap(&format!("contrast-palette-{name}"));
    }
}

/// A menu's lit line: its words, its key, and the red of one that deletes.
#[test]
fn a_lit_line_of_a_menu_reads() {
    for (name, theme) in themes() {
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme.clone(), SCALE).scripted() else { return };
        r.focus(Focus::Editor);
        r.sidebar_select(Row::Conn { id: "pg".into(), grouped: false });
        r.key(NamedKey::ContextMenu, NONE);
        let lines = r.menu_items().expect("the menu is open").len();
        for _ in 0..lines {
            r.key(NamedKey::ArrowDown, NONE);
            // The menu alone: the sidebar's own lit row is in the selection's colour too.
            let menu = r.menu_rect().unwrap();
            reads_in(&r, menu, theme.sel, 1, &format!("{name}: {:?}", r.menu_lit()));
        }
        r.snap(&format!("contrast-menu-{name}"));
    }
}

/// Selected cells of the grid: a number, a text, NULL and a binary value with its size.
#[test]
fn selected_cells_read() {
    for (name, theme) in themes() {
        let Some(mut r) = Rig::builder().theme(theme.clone(), SCALE).start() else { return };
        r.run_to_end("SELECT 12345 AS n, 'some text' AS t, NULL AS none, x'010203' AS b");
        r.focus(Focus::Results);
        r.chord("a", M::CONTROL);
        r.snap(&format!("contrast-grid-{name}"));
        // The cells are too near to each other to be told apart as pieces: what is looked for is
        // that each kind of cell has the colour that reads there.
        let grid = r.layout().results;
        let shown: HashSet<u32> = (grid.y..grid.bottom())
            .flat_map(|y| (grid.x..grid.right()).map(move |x| (x, y)))
            .map(|(x, y)| r.buf[(y * r.w as i32 + x) as usize] & 0xffffff)
            .collect();
        let ink = theme.ink(Some(theme.sel));
        for (what, c) in [("the number", ink.fg), ("NULL and the size", ink.faint), ("the bytes", ink.binary)] {
            assert!(shown.contains(&c), "{name}: {what} is not in #{c:06x}");
        }
    }
}
