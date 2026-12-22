use super::*;
use crate::canvas::Canvas;
use crate::theme::LATTE;
use crate::theme::Theme;
use crate::widgets::{InputState, MemoryHost};
use crate::window::{App, Context, Event, Offscreen};
use std::path::PathBuf;
use std::time::Duration;

/// A small result with every kind of cell, and text in several scripts.
struct Sample {
    rows: u64,
    generation: u64,
    /// An open row's payload shows members inside it, as a source that sees into JSON does.
    nested: bool,
    /// As many more members under the payload, as a large JSON value gives.
    members: usize,
    /// The times of `created_at` read longer, with an offset after them: another look.
    offsets: bool,
}

const COLUMNS: [(&str, Align); 9] = [
    ("id", Align::Right),
    ("customer_name", Align::Left),
    ("city", Align::Left),
    ("amount", Align::Right),
    ("created_at", Align::Left),
    ("note", Align::Left),
    ("payload", Align::Left),
    ("deleted_at", Align::Left),
    ("active", Align::Left),
];

const NAMES: [&str; 8] =
    ["Müller GmbH", "株式会社サンプル", "شركة الأمل", "Acme Corporation", "Øresund ApS", "北京科技有限公司", "Café Zoë 🎉", "O'Brien & Sons"];
const CITIES: [&str; 6] = ["Zürich", "東京", "القاهرة", "São Paulo", "서울", "Kraków"];

impl GridSource for Sample {
    fn row_count(&self) -> u64 {
        self.rows
    }

    fn column_count(&self) -> usize {
        COLUMNS.len()
    }

    fn column_name(&self, col: usize) -> &str {
        COLUMNS[col].0
    }

    fn column_align(&self, col: usize) -> Align {
        COLUMNS[col].1
    }

    fn column_type(&self, col: usize) -> &str {
        ["int4", "character varying(120)", "text", "numeric(12,2)", "timestamp without time zone", "text", "bytea", "", "bool"][col]
    }

    fn cell(&self, row: u64, col: usize, out: &mut String) -> CellKind {
        use std::fmt::Write;
        let i = row as usize;
        match col {
            0 => {
                let _ = write!(out, "{}", 1000 + row);
                CellKind::Number
            }
            1 => {
                out.push_str(NAMES[i % NAMES.len()]);
                CellKind::Text
            }
            2 => {
                out.push_str(CITIES[i % CITIES.len()]);
                CellKind::Text
            }
            3 => {
                let _ = write!(out, "{}.{:02}", (row * 7919) % 100_000, row % 100);
                CellKind::Number
            }
            4 => {
                let _ = write!(out, "2026-{:02}-{:02} {:02}:{:02}:00", row % 12 + 1, row % 28 + 1, row % 24, row % 60);
                if self.offsets {
                    out.push_str(".000+01:00");
                }
                CellKind::Text
            }
            5 => {
                match i % 4 {
                    0 => out.push_str("first line\nsecond line\r\nthird"),
                    1 => out.push_str("A rather long note that will not fit into its column at the default width, with more words"),
                    2 => out.push_str("emoji 😀👍 and ☃ snow"),
                    _ => out.push_str("short"),
                }
                CellKind::Text
            }
            6 => {
                if i.is_multiple_of(3) {
                    return CellKind::Null;
                }
                out.push_str("0x89504E470D0A1A0A… 2,048 bytes");
                CellKind::Binary
            }
            7 => {
                if i % 5 != 2 {
                    return CellKind::Null;
                }
                out.push_str("2026-11-01 08:00:00");
                CellKind::Text
            }
            _ => {
                out.push_str(if i.is_multiple_of(2) { "true" } else { "false" });
                CellKind::Text
            }
        }
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn details(&self, row: u64, out: &mut Vec<DetailLine>) {
        for col in 0..self.column_count() {
            let mut value = String::new();
            let kind = self.cell(row, col, &mut value);
            out.push(DetailLine { depth: 0, name: self.column_name(col).to_string(), value, kind, col });
            if self.nested && col == 6 {
                let member = |depth: u16, name: &str, value: &str, kind: CellKind| DetailLine { depth, name: name.into(), value: value.into(), kind, col };
                out.push(member(1, "Region", "west", CellKind::Text));
                out.push(member(1, "items", r#"[{"sku":"A-1","qty":2}]"#, CellKind::Text));
                out.push(member(2, "[0]", r#"{"sku":"A-1","qty":2}"#, CellKind::Text));
                out.push(member(3, "qty", "2", CellKind::Number));
                out.push(member(3, "sku", "A-1", CellKind::Text));
                out.push(member(1, "deleted", "", CellKind::Null));
            }
            if col == 6 {
                out.extend((0..self.members).map(|i| DetailLine { depth: 1, name: format!("m{i}"), value: i.to_string(), kind: CellKind::Number, col }));
            }
        }
    }

    fn look(&self) -> u64 {
        u64::from(self.offsets)
    }
}

/// A window holding only a grid: the window's events become the grid's input as in the app,
/// at the window's time `now`, and steps glide as `glide` says.
struct View {
    grid: Grid,
    text: Text,
    theme: Theme,
    src: Sample,
    now: Instant,
    glide: bool,
    /// The window's size and scale, as it last said.
    rect: Rect,
    scale: f32,
    input: InputState,
    host: MemoryHost,
}

impl View {
    /// Hands `input` to the grid.
    fn send(&mut self, input: &Input) -> Reply<GridAction> {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: self.scale, now: self.now, glide: self.glide };
        self.grid.handle(&mut ui, &mut self.host, input, &self.src)
    }
}

impl App for View {
    type Msg = ();

    fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.text.set_px(14.0 * scale);
    }

    fn resize(&mut self, w: u32, h: u32) {
        self.rect = Rect::new(0, 0, w as i32, h as i32);
    }

    fn draw(&mut self, c: &mut Canvas) {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: self.scale, now: self.now, glide: self.glide };
        self.grid.draw(c, &mut ui, self.rect, &self.src);
    }

    fn animate(&mut self, now: Instant) -> bool {
        self.grid.animate(now)
    }

    fn event(&mut self, _cx: &mut Context, ev: Event) -> bool {
        match self.input.translate(&ev, self.now) {
            Some(input) => self.send(&input).redraw(),
            None => false,
        }
    }

    fn message(&mut self, _cx: &mut Context, _msg: ()) -> bool {
        false
    }
}

/// The grid in a `w`x`h` window, laid out by a first frame; `None` (the test skips) without
/// fonts.
fn view(w: u32, h: u32, scale: f32, theme: Theme) -> Option<(View, Offscreen<()>)> {
    let mut v = View {
        grid: Grid::new(),
        text: Text::for_test(14.0)?,
        theme,
        src: Sample { rows: 200, generation: 1, nested: false, members: 0, offsets: false },
        now: Instant::now(),
        glide: false,
        rect: Rect::default(),
        scale,
        input: InputState::default(),
        host: MemoryHost::default(),
    };
    let mut off = Offscreen::new(w, h, scale);
    off.start(&mut v);
    // The first frame lays the grid out (row height, widths).
    off.frame(&mut v, Instant::now());
    Some((v, off))
}

fn mods(v: &mut View, off: &mut Offscreen<()>, m: ModifiersState) {
    off.event(v, Event::Modifiers(m));
}

/// Clicks at (x, y) and lets go.
fn click(v: &mut View, off: &mut Offscreen<()>, x: f64, y: f64) {
    off.event(v, Event::PointerMoved { x, y });
    off.event(v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(v, Event::Button { button: MouseButton::Left, pressed: false });
}

/// The centre of a cell on screen.
fn cell_at(g: &Grid, row: u64, col: usize) -> (f64, f64) {
    let b = g.body();
    let x = b.x as i64 + g.offsets[col] + g.widths[col] as i64 / 2 - g.scroll().0;
    let y = b.y as i64 + g.row_top(row) + g.row_h as i64 / 2 - g.scroll().1;
    (x as f64, y as f64)
}

/// Keys go to the grid as input with the modifiers held (building a winit `KeyEvent` is not
/// possible outside winit).
fn key(v: &mut View, k: NamedKey, times: usize) {
    for _ in 0..times {
        let mods = v.input.mods;
        v.send(&Input::named(k, mods));
    }
}

/// A character key with the modifiers held (Ctrl+A).
fn chord(v: &mut View, s: &str) -> Reply<GridAction> {
    let mods = v.input.mods;
    v.send(&Input::chord(s, mods))
}

/// The centre of a rect, as a pointer's position.
fn centre(r: Rect) -> (f64, f64) {
    ((r.x + r.w / 2) as f64, (r.y + r.h / 2) as f64)
}

/// A right click at (x, y): what the grid asks for.
fn right_click(v: &mut View, off: &mut Offscreen<()>, x: f64, y: f64) -> Reply<GridAction> {
    off.event(v, Event::PointerMoved { x, y });
    let mods = v.input.mods;
    let r = v.send(&Input::Press { x, y, button: MouseButton::Right, clicks: 1, mods });
    v.send(&Input::Release { x, y, button: MouseButton::Right });
    r
}

/// A row's chevron opens it under itself: a line per column, its name and value, and the rows
/// below move down by the lines; the chevron again closes it.
#[test]
fn a_row_opens_under_itself_and_the_rows_below_move_down() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let below = cell_at(&v.grid, 3, 1).1;
    let (x, y) = centre(v.grid.expander_rect(2).unwrap());
    assert_eq!(v.grid.hit(x, y), Hit::Expander(2));
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.open_rows(), vec![2]);
    let lines = v.grid.details(2).unwrap();
    let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, COLUMNS.map(|c| c.0));
    assert_eq!((lines[1].value.as_str(), lines[1].kind, lines[1].col), (NAMES[2], CellKind::Text, 1));
    assert_eq!(lines[6].kind, CellKind::Binary);
    let moved = v.grid.lines_h(COLUMNS.len()) as f64;
    assert_eq!(cell_at(&v.grid, 3, 1).1, below + moved, "the next row moved down by the lines");
    assert_eq!(v.grid.hit(cell_at(&v.grid, 3, 1).0, cell_at(&v.grid, 3, 1).1), Hit::Cell(Cell { row: 3, col: 1 }));
    let (lx, ly) = centre(v.grid.line_rect(2, 4).unwrap());
    assert_eq!(v.grid.hit(lx, ly), Hit::Detail { row: 2, line: 4 });
    assert_eq!(v.grid.hit(5.0, ly), Hit::None, "the row numbers beside the lines");
    assert_eq!(v.grid.max_y(), 200 * v.grid.row_h as i64 + moved as i64 + v.grid.gutter() as i64 - v.grid.body().h as i64);
    click(&mut v, &mut off, x, y);
    assert!(v.grid.open_rows().is_empty());
    assert_eq!(cell_at(&v.grid, 3, 1).1, below);
}

/// Space opens the selected rows, and closes them once all are open; a selection of every row
/// opens the cursor's alone.
#[test]
fn space_opens_and_closes_the_selected_rows() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.open_rows(), vec![3]);
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    key(&mut v, NamedKey::ArrowDown, 2);
    mods(&mut v, &mut off, ModifiersState::empty());
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.open_rows(), vec![3, 4, 5], "the closed ones open, the open one stays");
    key(&mut v, NamedKey::Space, 1);
    assert!(v.grid.open_rows().is_empty(), "all were open: all close");
    mods(&mut v, &mut off, ModifiersState::CONTROL);
    chord(&mut v, "a");
    mods(&mut v, &mut off, ModifiersState::empty());
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.open_rows(), vec![v.grid.cursor().row], "every row selected: the cursor's alone");
    // The cursor's row shows with its lines: here at the end, scrolled up to them.
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.scroll().1, v.grid.max_y());
}

/// A line that holds others starts folded: a click on its chevron shows them, each holder of
/// its own folded in turn, and again hides them; the rows below move by the lines that show.
#[test]
fn a_line_that_holds_others_folds() {
    let Some((mut v, mut off)) = view(1100, 620, 1.0, Theme::default()) else { return };
    v.src.nested = true;
    let (x, y) = centre(v.grid.expander_rect(2).unwrap());
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.details(2).unwrap().len(), COLUMNS.len() + 6, "every line is the row's, shown or not");
    assert!(v.grid.line_rect(2, 7).is_none(), "the payload's members fold away");
    assert!(v.grid.fold_rect(2, 5).is_none(), "a line that holds none has no chevron");
    let below = cell_at(&v.grid, 3, 1).1;
    let (fx, fy) = centre(v.grid.fold_rect(2, 6).unwrap());
    assert_eq!(v.grid.hit(fx, fy), Hit::Fold { row: 2, line: 6 });
    click(&mut v, &mut off, fx, fy);
    assert!(v.grid.is_unfolded(2, 6));
    assert_eq!(v.grid.picked(), Some((2, 6)));
    assert!(v.grid.line_rect(2, 7).is_some());
    assert!(v.grid.line_rect(2, 9).is_none(), "items' own members stay folded");
    assert_eq!(cell_at(&v.grid, 3, 1).1, below + 3.0 * v.grid.row_h as f64, "Region, items and deleted show");
    let (ix, iy) = centre(v.grid.fold_rect(2, 8).unwrap());
    click(&mut v, &mut off, ix, iy);
    let (lx, ly) = centre(v.grid.line_rect(2, 9).unwrap());
    assert_eq!(v.grid.hit(lx, ly), Hit::Detail { row: 2, line: 9 }, "past the chevron, the line");
    click(&mut v, &mut off, lx, ly);
    assert_eq!(v.grid.picked(), Some((2, 9)));
    // The payload folded: its members hide, items' too, which stays unfolded for the next time.
    assert!(v.grid.toggle_line(2, 6));
    assert!(v.grid.line_rect(2, 9).is_none() && v.grid.is_unfolded(2, 8));
    assert_eq!(v.grid.picked(), None, "the picked line folded away");
    assert_eq!(cell_at(&v.grid, 3, 1).1, below);
    assert!(!v.grid.toggle_line(2, 5), "a line that holds none");
}

/// Held down, Space repeats: the rows open or close once per press, not on every repeat.
#[test]
fn a_held_space_toggles_once() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    key(&mut v, NamedKey::Space, 1);
    let mut held = Input::named(NamedKey::Space, ModifiersState::empty());
    if let Input::Key(k) = &mut held {
        k.repeat = true;
    }
    for _ in 0..3 {
        v.send(&held);
    }
    assert_eq!(v.grid.open_rows(), vec![3], "opened by the press, and left so by its repeats");
}

/// The rows Space acts on, which the grid's menu names: the selected ones, or the cursor's
/// alone of a selection of more than [`TOGGLE_ROWS`] or of whole columns.
/// Space on many rows of large values opens them until they hold [`TOGGLE_LINES`] lines, the
/// cursor's first: each row's lines are read at once, which takes long for so many. Space
/// again opens more.
#[test]
fn space_opens_rows_until_they_hold_enough_lines() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    v.src.members = 3000;
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    v.grid.select_rows(40, 10);
    key(&mut v, NamedKey::Space, 1);
    let open = v.grid.open_rows();
    let per_row = COLUMNS.len() + 3000;
    assert_eq!(open.len(), TOGGLE_LINES.div_ceil(per_row), "{open:?}");
    assert_eq!(open[0], 10, "the cursor's first, then the selection's from its top");
    assert_eq!(open[1], 11);
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.open_rows().len(), 2 * TOGGLE_LINES.div_ceil(per_row), "more open");
    v.src.members = 0;
    v.grid.close_rows();
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.open_rows().len(), 31, "small rows: all of them");
}

/// A picked line lets go once the cursor goes elsewhere (a click on a cell, an arrow key, rows
/// selected), so it is not drawn picked while Ctrl+C copies another cell.
#[test]
fn a_picked_line_lets_go_when_the_cursor_moves() {
    let Some((mut v, mut off)) = view(1100, 620, 1.0, Theme::default()) else { return };
    let (x, y) = centre(v.grid.expander_rect(2).unwrap());
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    fn pick(v: &mut View, off: &mut Offscreen<()>) {
        let (lx, ly) = centre(v.grid.line_rect(2, 1).unwrap());
        click(v, off, lx, ly);
        assert_eq!(v.grid.picked(), Some((2, 1)));
    }
    pick(&mut v, &mut off);
    let (cx, cy) = cell_at(&v.grid, 0, 3);
    click(&mut v, &mut off, cx, cy);
    assert_eq!(v.grid.picked(), None, "a cell clicked");
    pick(&mut v, &mut off);
    key(&mut v, NamedKey::ArrowDown, 1);
    assert_eq!(v.grid.picked(), None, "an arrow key");
    pick(&mut v, &mut off);
    v.grid.select_rows(0, 1);
    assert_eq!(v.grid.picked(), None, "rows selected");
    pick(&mut v, &mut off);
    v.grid.select_cell(Cell { row: 5, col: 0 }, Instant::now());
    assert_eq!(v.grid.picked(), None, "a cell selected");
}

/// The row at the top of the view counts the lines of the open rows above it: a paused
/// result's next page is fetched by it.
#[test]
fn the_first_row_in_view_counts_the_open_rows_above_it() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    v.src.nested = true;
    let (x, y) = centre(v.grid.expander_rect(0).unwrap());
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    let top = v.grid.row_top(2);
    v.grid.scroll_to(0, top);
    assert_eq!(v.grid.scroll().1, top);
    assert_eq!(v.grid.first_row(), 2);
    assert!(top / v.grid.row_height() as i64 > 2, "counted as plain rows, a later one");
}

#[test]
fn the_rows_space_acts_on_are_known() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    assert_eq!(v.grid.toggle_rows(), Some(3..=3));
    v.grid.select_rows(3, 9);
    assert_eq!(v.grid.toggle_rows(), Some(3..=9));
    mods(&mut v, &mut off, ModifiersState::CONTROL);
    chord(&mut v, "a");
    mods(&mut v, &mut off, ModifiersState::empty());
    let cursor = v.grid.cursor().row;
    assert_eq!(v.grid.toggle_rows(), Some(cursor..=cursor), "every row selected: the cursor's");
    v.grid.select_columns(1, 1);
    let cursor = v.grid.cursor().row;
    assert_eq!(v.grid.toggle_rows(), Some(cursor..=cursor), "a column: the cursor's");
}

/// A right click on a row's chevron or number outside the selection selects that row first, as
/// one on a cell or a header does, so that the menu's "Open the row" is that row's; inside a
/// selection of rows, it keeps the selection.
#[test]
fn a_right_click_on_a_rows_chevron_or_number_selects_the_row() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    let (ex, ey) = centre(v.grid.expander_rect(10).unwrap());
    right_click(&mut v, &mut off, ex, ey);
    let sel = v.grid.selection().unwrap();
    assert_eq!((sel.rows, sel.mode), (10..=10, SelectionMode::Rows), "the chevron's row");
    let number_x = (v.grid.body().x - 5) as f64;
    let (_, ny) = cell_at(&v.grid, 12, 0);
    right_click(&mut v, &mut off, number_x, ny);
    assert_eq!(v.grid.selection().unwrap().rows, 12..=12, "the number's row");
    v.grid.select_rows(4, 8);
    let (_, ny) = cell_at(&v.grid, 6, 0);
    right_click(&mut v, &mut off, number_x, ny);
    assert_eq!(v.grid.selection().unwrap().rows, 4..=8, "a row of the selection keeps it");
}

/// A click on a line picks it and puts the cursor on its column's cell; a right click picks it
/// and asks for its menu, where on a cell it asks for the grid's.
#[test]
fn a_line_is_picked_by_a_click_and_has_a_menu_of_its_own() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let (x, y) = centre(v.grid.expander_rect(1).unwrap());
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    let (lx, ly) = centre(v.grid.line_rect(1, 3).unwrap());
    click(&mut v, &mut off, lx, ly);
    assert_eq!(v.grid.picked(), Some((1, 3)));
    assert_eq!(v.grid.cursor(), Cell { row: 1, col: 3 });
    let (lx, ly) = centre(v.grid.line_rect(1, 5).unwrap());
    let r = right_click(&mut v, &mut off, lx, ly);
    assert!(matches!(r, Reply::Action(GridAction::DetailMenu { row: 1, line: 5, .. })), "{r:?}");
    assert_eq!(v.grid.picked(), Some((1, 5)));
    let (cx, cy) = cell_at(&v.grid, 4, 2);
    assert!(matches!(right_click(&mut v, &mut off, cx, cy), Reply::Action(GridAction::Menu(_))));
    assert_eq!(v.grid.cursor(), Cell { row: 4, col: 2 });
}

/// The open rows close when the rows are put in another order or filtered (the caller forgets
/// the cells) and when another result comes.
#[test]
fn the_open_rows_close_when_the_rows_change() {
    let Some((mut v, mut off)) = view(1100, 500, 1.0, Theme::default()) else { return };
    let ui_open = |v: &mut View, row: u64| {
        let now = v.now;
        v.grid.toggle_row(&v.src, row, now)
    };
    assert!(ui_open(&mut v, 4));
    v.grid.forget_cells();
    assert!(v.grid.open_rows().is_empty(), "sorted or filtered");
    assert!(ui_open(&mut v, 4));
    v.src.generation += 1;
    off.frame(&mut v, Instant::now());
    assert!(v.grid.open_rows().is_empty(), "another result");
    assert!(ui_open(&mut v, 4));
    v.src.rows = 3;
    off.frame(&mut v, Instant::now());
    assert!(v.grid.open_rows().is_empty(), "the row is gone");
}

/// With rows open the rows and lines that show are found by walking the open ones: scrolled
/// into a row's lines, that row draws (its lines show), and a drag across them selects rows.
#[test]
fn open_rows_scroll_and_draw_as_part_of_the_rows() {
    let Some((mut v, mut off)) = view(1100, 300, 1.0, Theme::default()) else { return };
    for row in [0, 1, 150] {
        let now = v.now;
        v.grid.toggle_row(&v.src, row, now);
    }
    off.frame(&mut v, Instant::now());
    let rh = v.grid.row_h as i64;
    let lines = v.grid.lines_h(COLUMNS.len());
    // Into row 1's lines: row 1 is the first that draws.
    v.grid.scroll_to(0, v.grid.row_top(1) + rh + lines / 2);
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.visible().0.start, 1);
    assert_eq!(v.grid.part_at(v.grid.row_top(1) + rh + v.grid.px(details::PAD_Y) as i64), Some(details::Part::Detail(1, Some(0))));
    assert_eq!(v.grid.part_at(v.grid.row_top(2)), Some(details::Part::Row(2)));
    assert_eq!(v.grid.part_at(v.grid.row_top(151)), Some(details::Part::Row(151)));
    assert_eq!(v.grid.part_at(v.grid.row_top(150) + rh), Some(details::Part::Detail(150, None)), "the padding above the lines");
    // To the end: the last row shows whole.
    v.grid.scroll_to(0, v.grid.max_y());
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.visible().0.end, 200);
    assert_eq!(v.grid.row_top(199) + rh, 200 * rh + 3 * lines);
}

fn snapshot_dir() -> PathBuf {
    let dir = std::env::var_os("KVERO_SNAPSHOT_DIR").map_or_else(|| std::env::temp_dir().join("kvero-grid-snapshots"), PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn save(off: &mut Offscreen<()>, v: &mut View, name: &str) {
    off.frame(v, Instant::now());
    std::fs::write(snapshot_dir().join(format!("{name}.ppm")), off.ppm()).unwrap();
}

/// Renders the grid in several states to `$KVERO_SNAPSHOT_DIR` (default
/// `$TMPDIR/kvero-grid-snapshots`) as PPM files, to be looked at:
/// `cargo test -p kvero-ui grid_snapshots -- --ignored`.
#[test]
#[ignore]
fn grid_snapshots() {
    // Plain: the first rows, the cursor in the first cell.
    let Some((mut v, mut off)) = view(1100, 520, 1.0, Theme::default()) else { return };
    save(&mut off, &mut v, "plain");

    // A block selected with Shift+arrows, after a click.
    let (x, y) = cell_at(&v.grid, 2, 1);
    click(&mut v, &mut off, x, y);
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    key(&mut v, NamedKey::ArrowDown, 4);
    key(&mut v, NamedKey::ArrowRight, 2);
    mods(&mut v, &mut off, ModifiersState::empty());
    save(&mut off, &mut v, "selection");

    // Rows 5–8 by their numbers, dragged.
    let (_, y5) = cell_at(&v.grid, 5, 0);
    let (_, y8) = cell_at(&v.grid, 8, 0);
    let rx = v.grid.body().x as f64 - 5.0;
    off.event(&mut v, Event::PointerMoved { x: rx, y: y5 });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: rx, y: y8 });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    save(&mut off, &mut v, "rows");

    // Row 2 open under itself, its payload's members unfolded inside it (items', [0], folded), a
    // line of it picked, and the pointer on row 10's chevron.
    let Some((mut v, mut off)) = view(1100, 620, 1.0, Theme::default()) else { return };
    v.src.nested = true;
    let (x, y) = centre(v.grid.expander_rect(2).unwrap());
    click(&mut v, &mut off, x, y);
    off.frame(&mut v, Instant::now());
    v.grid.toggle_line(2, 6);
    v.grid.toggle_line(2, 8);
    let (lx, ly) = centre(v.grid.line_rect(2, 3).unwrap());
    click(&mut v, &mut off, lx, ly);
    let (ex, ey) = centre(v.grid.expander_rect(9).unwrap());
    off.event(&mut v, Event::PointerMoved { x: ex, y: ey });
    save(&mut off, &mut v, "open-row");

    // Scrolled down and to the right, with a column selected.
    v.grid.scroll_to(260, 60 * v.grid.row_h as i64 + 7);
    let (x, _) = cell_at(&v.grid, 0, 4);
    let hy = (v.grid.rect.y + 5) as f64;
    click(&mut v, &mut off, x, hy);
    save(&mut off, &mut v, "scrolled");

    // Wide columns: the note sized to its content by a double-click on its edge, the name
    // dragged wider. The view is wide enough to show the note's edge at the columns' start
    // widths, as a click can only reach an edge on screen.
    let Some((mut v, mut off)) = view(1600, 520, 1.0, Theme::default()) else { return };
    let edge = |g: &Grid, col: usize| ((g.body().x as i64 + g.offsets[col + 1] - g.scroll().0) as f64 - 1.0, (g.rect.y + 6) as f64);
    let (note_w, name_w) = (v.grid.column_widths()[5], v.grid.column_widths()[1]);
    let (ex, ey) = edge(&v.grid, 5);
    assert_eq!(v.grid.hit(ex, ey), Hit::ColumnEdge(5));
    click(&mut v, &mut off, ex, ey);
    click(&mut v, &mut off, ex, ey);
    assert!(v.grid.column_widths()[5] > note_w, "the note is sized to its content");
    let (ex, ey) = edge(&v.grid, 1);
    off.event(&mut v, Event::PointerMoved { x: ex, y: ey });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: ex + 90.0, y: ey });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    assert_eq!(v.grid.column_widths()[1], name_w + 90, "the name is dragged wider");
    save(&mut off, &mut v, "wide");

    // Text in other scripts, bigger: CJK, Arabic, emoji at 2x.
    let Some((mut v, mut off)) = view(1400, 700, 2.0, Theme::default()) else { return };
    let (x, y) = cell_at(&v.grid, 1, 2);
    click(&mut v, &mut off, x, y);
    save(&mut off, &mut v, "intl-2x");

    // The light theme, with a selection.
    let Some((mut v, mut off)) = view(1100, 520, 1.0, Theme::of(LATTE)) else { return };
    let (x, y) = cell_at(&v.grid, 3, 2);
    click(&mut v, &mut off, x, y);
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    let (x, y) = cell_at(&v.grid, 6, 4);
    click(&mut v, &mut off, x, y);
    save(&mut off, &mut v, "light");
    eprintln!("snapshots in {}", snapshot_dir().display());
}

/// Only the visible cells are shaped, and scrolling a row shapes only the new row.
#[test]
fn shapes_only_what_shows() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    let (rows, cols) = v.grid.visible();
    let shown = (rows.end - rows.start) * (cols.end - cols.start) as u64;
    // Sampling the first rows for column widths shapes those too.
    let first = v.grid.runs_shaped();
    assert!(first <= shown + rows.end + SAMPLE_ROWS * COLUMNS.len() as u64, "{first} for {shown} shown");
    let before = v.grid.runs_shaped();
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.runs_shaped(), before, "a second frame shapes nothing");
    // Down by sample rows plus one: the new row's cells and its number.
    v.grid.scroll_to(0, (SAMPLE_ROWS as i64 + 5) * v.grid.row_h as i64);
    off.frame(&mut v, Instant::now());
    let at = v.grid.runs_shaped();
    v.grid.scroll_to(0, (SAMPLE_ROWS as i64 + 6) * v.grid.row_h as i64);
    off.frame(&mut v, Instant::now());
    let (_, cols) = v.grid.visible();
    assert_eq!(v.grid.runs_shaped() - at, (cols.end - cols.start) as u64 + 1);
}

/// The kept runs stay around two screens however far the grid scrolls.
#[test]
fn run_cache_stays_bounded() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    v.src.rows = 5000;
    off.frame(&mut v, Instant::now());
    let (rows, cols) = v.grid.visible();
    let shown = ((rows.end - rows.start) as usize) * (cols.end - cols.start + 1);
    for step in 0..300 {
        v.grid.scroll_to(0, step * 15 * v.grid.row_h as i64);
        off.frame(&mut v, Instant::now());
        assert!(v.grid.runs_kept() <= (2 * shown).max(512) + shown, "{} kept at step {step}", v.grid.runs_kept());
    }
}

/// Arrows move the cursor and scroll it into view; Shift extends; Ctrl+arrows go to the ends;
/// Page Down moves a page; the selection reads back.
#[test]
fn keyboard_moves_and_selects() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    key(&mut v, NamedKey::ArrowDown, 3);
    key(&mut v, NamedKey::ArrowRight, 2);
    assert_eq!(v.grid.cursor(), Cell { row: 3, col: 2 });
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    key(&mut v, NamedKey::ArrowDown, 2);
    key(&mut v, NamedKey::ArrowLeft, 1);
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols, s.mode), (3..=5, 1..=2, SelectionMode::Cells));
    mods(&mut v, &mut off, ModifiersState::empty());
    key(&mut v, NamedKey::PageDown, 1);
    let page = v.grid.page_rows() as u64;
    assert_eq!(v.grid.cursor().row, 5 + page);
    let s = v.grid.selection().unwrap();
    assert_eq!(s.rows, 5 + page..=5 + page, "a plain move collapses the block");
    // The cursor row shows whole.
    let (_, y) = cell_at(&v.grid, v.grid.cursor().row, 0);
    assert!(v.grid.body().contains(10.0 + v.grid.body().x as f64, y));
    mods(&mut v, &mut off, ModifiersState::CONTROL);
    key(&mut v, NamedKey::ArrowDown, 1);
    key(&mut v, NamedKey::ArrowRight, 1);
    assert_eq!(v.grid.cursor(), Cell { row: 199, col: COLUMNS.len() - 1 });
    let (sx, sy) = v.grid.scroll();
    assert_eq!((sx, sy), (v.grid.max_x(), v.grid.max_y()));
    chord(&mut v, "a");
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols), (0..=199, 0..=COLUMNS.len() - 1));
    // Shift+Space: the rows of the selection.
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    key(&mut v, NamedKey::ArrowUp, 1);
    key(&mut v, NamedKey::Space, 1);
    assert_eq!(v.grid.selection().unwrap().mode, SelectionMode::Rows);
}

/// A drag selects a block; header and row-number clicks select columns and rows; Shift+click
/// extends.
#[test]
fn mouse_selects_blocks_rows_and_columns() {
    let Some((mut v, mut off)) = view(1100, 400, 1.0, Theme::default()) else { return };
    let (x0, y0) = cell_at(&v.grid, 1, 1);
    let (x1, y1) = cell_at(&v.grid, 4, 3);
    off.event(&mut v, Event::PointerMoved { x: x0, y: y0 });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: x1, y: y1 });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols, s.mode), (1..=4, 1..=3, SelectionMode::Cells));
    // A column header, then Shift+click another.
    let head_y = (v.grid.rect.y + 4) as f64;
    let x = cell_at(&v.grid, 0, 2).0;
    click(&mut v, &mut off, x, head_y);
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    let x = cell_at(&v.grid, 0, 4).0;
    click(&mut v, &mut off, x, head_y);
    mods(&mut v, &mut off, ModifiersState::empty());
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols, s.mode), (0..=199, 2..=4, SelectionMode::Columns));
    // A row number, right of the chevron that opens the row.
    let y = cell_at(&v.grid, 7, 0).1;
    let x = v.grid.body().x as f64 - 5.0;
    click(&mut v, &mut off, x, y);
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols, s.mode), (7..=7, 0..=COLUMNS.len() - 1, SelectionMode::Rows));
}

/// Dragging a column edge resizes it; a double-click sizes it to the widest visible value.
#[test]
fn columns_resize_and_autosize() {
    let Some((mut v, mut off)) = view(1100, 400, 1.0, Theme::default()) else { return };
    let w0 = v.grid.column_widths()[1];
    let edge_x = (v.grid.body().x as i64 + v.grid.offsets[2]) as f64 - 1.0;
    let y = (v.grid.rect.y + 6) as f64;
    off.event(&mut v, Event::PointerMoved { x: edge_x, y });
    assert_eq!(v.grid.cursor_icon(), CursorIcon::ColResize);
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: edge_x + 50.0, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    assert_eq!(v.grid.column_widths()[1], w0 + 50);
    assert_eq!(v.grid.offsets[2], v.grid.offsets[1] + (w0 + 50) as i64);
    // Never narrower than the minimum. (A second press soon after would be a double-click.)
    v.now += Duration::from_secs(1);
    off.event(&mut v, Event::PointerMoved { x: edge_x + 50.0, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: 0.0, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    assert_eq!(v.grid.column_widths()[1], v.grid.px(MIN_COL));
    // The long note column, double-clicked: wider than its start, and its longest visible
    // value fits.
    let note_w = v.grid.column_widths()[5];
    assert_eq!(note_w, v.grid.px(START_COL_MAX));
    let ex = (v.grid.body().x as i64 + v.grid.offsets[6] - v.grid.scroll().0) as f64 - 1.0;
    click(&mut v, &mut off, ex, y);
    click(&mut v, &mut off, ex, y);
    let w = v.grid.column_widths()[5];
    let longest = v.text.measure("A rather long note that will not fit into its column at the default width, with more words", Face::Sans);
    assert!(w as f32 >= longest + 2.0 * PAD && w > note_w, "{w} for {longest}");
}

/// A column's type shows after its name when the column is wide enough for it: every column
/// is made wide enough, unless the type alone would make it three times as wide as its name
/// and values need.
#[test]
fn header_types_and_widths() {
    let Some((v, _off)) = view(1400, 400, 1.0, Theme::default()) else { return };
    let g = &v.grid;
    let pad = 2.0 * PAD;
    let widths = g.column_widths().to_vec();
    for (col, &w) in widths.iter().enumerate() {
        let name = g.headers[col].width();
        let ty = g.types[col].width();
        let w = w as f32;
        let with_type = name + TYPE_GAP + ty + pad;
        // Either the type fits whole, or the column would have grown too much for it.
        assert!(ty == 0.0 || w >= with_type.floor() || with_type > (w.max(name + pad)) * TYPE_GROWTH - 1.0, "column {col}: {w} vs {with_type}");
    }
    // "created_at timestamp without time zone": small and faint, the long type is in too.
    assert!(widths[4] as f32 >= g.headers[4].width() + TYPE_GAP + g.types[4].width() + pad - 1.0);
    // "city text": a few pixels more, so it is in.
    assert!(widths[2] as f32 >= g.headers[2].width() + TYPE_GAP + g.types[2].width() + pad - 1.0);
}

/// A header its column has no room for has its name and full type as a tooltip: with the name
/// cut, or only the type left out. One that shows whole has none.
#[test]
fn a_cut_header_is_told_in_full() {
    let Some((mut v, mut off)) = view(1400, 400, 1.0, Theme::default()) else { return };
    let tip = |v: &View, col: usize| {
        let g = &v.grid;
        g.header_tip(&v.src, (g.body().x as i64 + g.offsets[col] - g.scroll().0 + 10) as f64, (g.rect.y + 6) as f64)
    };
    let narrow = |v: &mut View, off: &mut Offscreen<()>, col: usize, w: i32| {
        v.grid.resized(col, w);
        off.frame(v, Instant::now());
    };
    let name_w = v.grid.headers[1].width().ceil() as i32 + 2 * PAD as i32;
    let type_w = v.grid.types[1].width().ceil() as i32 + TYPE_GAP as i32;
    narrow(&mut v, &mut off, 1, name_w + type_w);
    assert_eq!(tip(&v, 1), None, "all of it shows");
    narrow(&mut v, &mut off, 1, name_w + type_w - 1);
    assert_eq!(tip(&v, 1).as_deref(), Some("customer_name\ncharacter varying(120)"), "the type has no room");
    narrow(&mut v, &mut off, 1, 48);
    assert_eq!(tip(&v, 1).as_deref(), Some("customer_name\ncharacter varying(120)"), "nor the name");
    // A column without a type, the last, scrolled into view.
    let at = v.grid.offsets[7];
    v.grid.scroll_to(at, 0);
    off.frame(&mut v, Instant::now());
    assert_eq!(tip(&v, 7), None);
    narrow(&mut v, &mut off, 7, 48);
    let end = v.grid.max_x();
    v.grid.scroll_to(end, 0);
    off.frame(&mut v, Instant::now());
    assert_eq!(tip(&v, 7).as_deref(), Some("deleted_at"));
}

/// The wheel glides by whole rows; Shift turns it sideways; a touchpad moves at once; the
/// scrollbar thumb drags.
#[test]
fn wheel_touchpad_and_scrollbar() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    v.glide = true;
    let t0 = Instant::now();
    v.now = t0;
    off.event(&mut v, Event::WheelLines { x: 0.0, y: -1.0 });
    assert!(v.grid.animating());
    assert_eq!(v.grid.scroll(), (0, 0), "nothing moved yet");
    off.frame(&mut v, t0 + crate::glide::GLIDE);
    assert_eq!(v.grid.scroll().1, 3 * v.grid.row_h as i64);
    assert!(!v.grid.animating());
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    off.event(&mut v, Event::WheelLines { x: 0.0, y: -1.0 });
    off.frame(&mut v, Instant::now() + crate::glide::GLIDE);
    assert!(v.grid.scroll().0 > 0);
    mods(&mut v, &mut off, ModifiersState::empty());
    off.event(&mut v, Event::WheelPixels { x: 0.0, y: -7.0 });
    assert_eq!(v.grid.scroll().1, 3 * v.grid.row_h as i64 + 7);
    // The thumb, dragged to the bottom of its track.
    let bar = v.grid.vbar().unwrap();
    let (track, thumb) = (bar.track, bar.thumb);
    let (tx, ty) = ((thumb.x + 2) as f64, (thumb.y + 2) as f64);
    off.event(&mut v, Event::PointerMoved { x: tx, y: ty });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: tx, y: (track.bottom() + 50) as f64 });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    assert_eq!(v.grid.scroll().1, v.grid.max_y());
}

/// A new result (another generation) starts over: widths, cursor and scroll.
#[test]
fn a_new_result_starts_over() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    key(&mut v, NamedKey::ArrowDown, 30);
    assert!(v.grid.scroll().1 > 0);
    v.src.generation += 1;
    off.frame(&mut v, Instant::now());
    assert_eq!((v.grid.cursor(), v.grid.scroll()), (Cell::default(), (0, 0)));
    // Rows streaming in keep everything.
    key(&mut v, NamedKey::ArrowDown, 5);
    v.src.rows += 100;
    let shaped = v.grid.runs_shaped();
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.cursor().row, 5);
    assert_eq!(v.grid.runs_shaped(), shaped, "nothing shown changed");
}

/// Cells that read differently in the same columns (another look: times in another zone) are
/// shaped again, and the widths, the cursor and the scroll stay; a column whose values grew is
/// widened to fit them on asking, and never narrowed by it.
#[test]
fn another_look_keeps_the_place_and_widens_on_asking() {
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    key(&mut v, NamedKey::ArrowDown, 30);
    let (cursor, scroll, widths) = (v.grid.cursor(), v.grid.scroll(), v.grid.column_widths().to_vec());
    let row = cursor.row;
    let before = v.grid.run(&v.src, &mut v.text, row, 4).0.width();
    v.src.offsets = true;
    off.frame(&mut v, Instant::now());
    assert_eq!((v.grid.cursor(), v.grid.scroll(), v.grid.column_widths()), (cursor, scroll, widths.as_slice()));
    let after = v.grid.run(&v.src, &mut v.text, row, 4).0.width();
    assert!(after > before, "shaped again: {after} against {before}");
    assert!(v.grid.widen_to_fit(4, &v.src, &mut v.text));
    let wide = v.grid.column_widths()[4];
    assert!(wide > widths[4] && wide as f32 >= after, "{wide} for {after}");
    assert!(!v.grid.widen_to_fit(4, &v.src, &mut v.text), "it fits now");
    v.src.offsets = false;
    off.frame(&mut v, Instant::now());
    assert!(!v.grid.widen_to_fit(4, &v.src, &mut v.text), "never narrower");
    assert_eq!(v.grid.column_widths()[4], wide);
    assert_eq!(v.grid.cursor(), cursor);
}

/// A column whose width the user dragged keeps it when its values come to read longer, until
/// it is fitted to them (a double-click on its edge).
#[test]
fn a_dragged_width_is_not_widened() {
    let Some((mut v, mut off)) = view(1400, 400, 1.0, Theme::default()) else { return };
    let y = (v.grid.rect.y + 6) as f64;
    let edge_x = (v.grid.body().x as i64 + v.grid.offsets[5] - v.grid.scroll().0) as f64 - 1.0;
    off.event(&mut v, Event::PointerMoved { x: edge_x, y });
    assert_eq!(v.grid.cursor_icon(), CursorIcon::ColResize);
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: edge_x - 20.0, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    let narrowed = v.grid.column_widths()[4];
    v.src.offsets = true;
    off.frame(&mut v, Instant::now());
    assert!(!v.grid.widen_to_fit(4, &v.src, &mut v.text), "the user's width stays");
    assert_eq!(v.grid.column_widths()[4], narrowed);
    // Fitted to its values, the column is theirs again.
    assert!(v.grid.autosize(4, &v.src, &mut v.text));
    assert!(v.grid.column_widths()[4] > narrowed);
}

/// B17: a result drawn before its rows came takes its widths from the first rows that come,
/// as one drawn with them does. Rows after those, and a width the user set, keep them.
#[test]
fn widths_come_from_the_first_rows() {
    let Some((v, _off)) = view(800, 300, 1.0, Theme::default()) else { return };
    let measured = v.grid.column_widths().to_vec();
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    v.src.rows = 0;
    v.src.generation += 1;
    off.frame(&mut v, Instant::now());
    let names = v.grid.column_widths().to_vec();
    assert!(names[5] < measured[5], "{names:?} against {measured:?}");
    v.src.rows = 3;
    off.frame(&mut v, Instant::now());
    let first = v.grid.column_widths().to_vec();
    assert!(first[5] > names[5], "the first rows size the columns: {first:?}");
    v.src.rows = 200;
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.column_widths(), first, "later rows leave them");
    // A column the user sized before any row came keeps its width; the others are measured.
    v.src.rows = 0;
    v.src.generation += 1;
    off.frame(&mut v, Instant::now());
    let edge_x = (v.grid.body().x as i64 + v.grid.offsets[2]) as f64 - 1.0;
    let y = (v.grid.rect.y + 6) as f64;
    off.event(&mut v, Event::PointerMoved { x: edge_x, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: true });
    off.event(&mut v, Event::PointerMoved { x: edge_x + 30.0, y });
    off.event(&mut v, Event::Button { button: MouseButton::Left, pressed: false });
    let sized = v.grid.column_widths()[1];
    v.src.rows = 200;
    off.frame(&mut v, Instant::now());
    assert_eq!(v.grid.column_widths()[1], sized);
    assert_eq!(v.grid.column_widths()[5], measured[5]);
}

/// A filter down to a few rows, or a taller view, brings the scroll back within its limits at
/// the next draw (bug B30): the rows show, clicks land on them, and no blank space is left
/// below the last row.
#[test]
fn the_scroll_stays_within_the_rows() {
    // 200 rows scrolled to the bottom, then filtered to 3 (the app sorts and filters by
    // forgetting the cells alone).
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    v.grid.scroll_to(0, i64::MAX);
    assert!(v.grid.scroll().1 > 4000);
    v.src.rows = 3;
    v.grid.forget_cells();
    off.frame(&mut v, Instant::now());
    assert_eq!((v.grid.max_y(), v.grid.scroll().1), (0, 0));
    let (x, y) = cell_at(&v.grid, 1, 1);
    assert_eq!(v.grid.hit(x, y), Hit::Cell(Cell { row: 1, col: 1 }));
    // Scrolled to the bottom and right, then the window grows: the last row and the last
    // column stay at the view's edges.
    let Some((mut v, mut off)) = view(800, 300, 1.0, Theme::default()) else { return };
    v.grid.scroll_to(i64::MAX, i64::MAX);
    let (x0, y0) = v.grid.scroll();
    let mut big = Offscreen::new(1600, 600, 1.0);
    big.start(&mut v);
    big.frame(&mut v, Instant::now());
    let (mx, my) = (v.grid.max_x(), v.grid.max_y());
    assert!(my < y0 && mx < x0, "{my} < {y0}, {mx} < {x0}");
    assert_eq!(v.grid.scroll(), (mx, my));
    // A glide under way when the view grows ends at the new limit by itself. (The grid takes
    // its size when it is drawn.)
    off.start(&mut v);
    off.frame(&mut v, Instant::now());
    v.grid.scroll_to(0, i64::MAX);
    v.glide = true;
    let now = v.now;
    v.send(&Input::WheelLines { x: 0.0, y: 1.0, mods: ModifiersState::empty() });
    assert!(v.grid.animating());
    big.start(&mut v);
    big.frame(&mut v, now + crate::glide::GLIDE);
    assert!(!v.grid.animating());
    assert_eq!(v.grid.scroll().1, v.grid.max_y());
}

/// An empty result draws a header and nothing else, and keys do nothing.
#[test]
fn an_empty_result_draws() {
    let Some((mut v, mut off)) = view(600, 200, 1.0, Theme::default()) else { return };
    v.src.rows = 0;
    v.src.generation += 1;
    off.frame(&mut v, Instant::now());
    assert!(!v.send(&Input::named(NamedKey::ArrowDown, ModifiersState::empty())).redraw());
    assert_eq!(v.grid.selection(), None);
    assert_eq!(v.grid.hit(300.0, 150.0), Hit::None);
}

/// Breaks become `⏎` (`\r\n` once), tabs spaces, other controls go; long text is cut at a
/// character boundary.
#[test]
fn one_line_draws_breaks_and_cuts() {
    let mut out = String::new();
    assert!(!one_line("a\r\nb\nc\rd\u{2029}e\tf\u{7}g", 512, &mut out));
    assert_eq!(out, "a⏎b⏎c⏎d⏎e fg");
    let long = "ä".repeat(400);
    assert!(one_line(&long, 511, &mut out));
    assert_eq!(out.len(), 510);
    assert!(!one_line("", 512, &mut out) && out.is_empty());
}

/// A plain click on a header asks to sort by its column, one with Shift does not, nor one let
/// go elsewhere; a right click outside the selection selects what it is on before it asks for
/// the menu, and one inside leaves the selection.
#[test]
fn header_clicks_sort_and_right_clicks_ask_for_the_menu() {
    let Some((mut v, mut off)) = view(1100, 400, 1.0, Theme::default()) else { return };
    let head_y = (v.grid.rect.y + 4) as f64;
    let (x2, x3) = (cell_at(&v.grid, 0, 2).0, cell_at(&v.grid, 0, 3).0);
    let press = |x: f64, y: f64, button, mods| Input::Press { x, y, button, clicks: 1, mods };
    let release = |x: f64, y: f64| Input::Release { x, y, button: MouseButton::Left };
    let none = ModifiersState::empty();
    v.send(&Input::PointerMove { x: x2, y: head_y });
    assert_eq!(v.send(&press(x2, head_y, MouseButton::Left, none)), Reply::Redraw);
    assert!(v.grid.held());
    assert_eq!(v.send(&release(x2, head_y)), Reply::Action(GridAction::Sort(2)));
    assert!(!v.grid.held());
    v.now += Duration::from_secs(1);
    v.send(&press(x2, head_y, MouseButton::Left, ModifiersState::SHIFT));
    assert_eq!(v.send(&release(x2, head_y)), Reply::Redraw, "Shift+click extends the selection");
    v.now += Duration::from_secs(1);
    v.send(&press(x2, head_y, MouseButton::Left, none));
    v.send(&Input::PointerMove { x: x3, y: head_y });
    assert_eq!(v.send(&release(x3, head_y)), Reply::Redraw, "dragged to another header");
    // A block selected, then a right click in it and one outside it.
    let (x0, y0) = cell_at(&v.grid, 1, 1);
    let (x1, y1) = cell_at(&v.grid, 4, 3);
    click(&mut v, &mut off, x0, y0);
    mods(&mut v, &mut off, ModifiersState::SHIFT);
    click(&mut v, &mut off, x1, y1);
    mods(&mut v, &mut off, none);
    let (xi, yi) = cell_at(&v.grid, 2, 2);
    assert_eq!(v.send(&press(xi, yi, MouseButton::Right, none)), Reply::Action(GridAction::Menu((xi as i32, yi as i32))));
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols), (1..=4, 1..=3), "inside: the selection stays");
    // Column 4 is in view at any face; how much of column 5 is depends on the face's widths
    // (with DejaVu Sans its middle is under the scrollbar).
    let (xo, yo) = cell_at(&v.grid, 7, 4);
    assert!(matches!(v.send(&press(xo, yo, MouseButton::Right, none)), Reply::Action(GridAction::Menu(_))));
    assert_eq!(v.grid.cursor(), Cell { row: 7, col: 4 });
    let s = v.grid.selection().unwrap();
    assert_eq!((s.rows, s.cols), (7..=7, 4..=4), "outside: the cell clicked");
    let x4 = cell_at(&v.grid, 0, 4).0;
    v.send(&press(x4, head_y, MouseButton::Right, none));
    let s = v.grid.selection().unwrap();
    assert_eq!((s.cols, s.mode), (4..=4, SelectionMode::Columns), "a header: its column");
}

/// The brightest pixel of `px` (`w` wide), by the sum of its channels, in columns `xs` of rows
/// `ys`.
fn brightest(px: &[u32], w: usize, xs: std::ops::Range<i32>, ys: std::ops::Range<i32>) -> u32 {
    let sum = |p: u32| ((p >> 16) & 0xff) + ((p >> 8) & 0xff) + (p & 0xff);
    ys.flat_map(|y| xs.clone().map(move |x| (x, y))).map(|(x, y)| sum(px[y as usize * w + x as usize])).max().unwrap_or(0)
}

/// A binary value's hex is in a small monospace in its colour and its size in small sans,
/// faint; a line break in a cell is faint among text in the cell's colour. Cells without
/// either are in one face. On screen nothing of the faint parts is brighter than `fg_faint`,
/// while the rest is.
#[test]
fn binary_sizes_and_line_breaks_are_faint() {
    let w = 2400usize;
    let Some((mut v, mut off)) = view(w as u32, 300, 1.0, Theme::default()) else { return };
    let faint = brightest(&[v.theme.fg_faint], 1, 0..1, 0..1);
    let px = off.frame(&mut v, Instant::now()).to_vec();
    let (body, pad, row_h, face) = (v.grid.body(), v.grid.pad(), v.grid.row_h, v.grid.face);
    let left = |g: &Grid, col: usize| body.x + (g.offsets[col] - g.scroll().0) as i32 + pad;
    let band = |row: i32| body.y + row * row_h..body.y + (row + 1) * row_h;

    // Row 0's note: "first line⏎second line⏎third".
    let note = "first line\u{23ce}second line\u{23ce}third";
    let x = left(&v.grid, 5);
    let (run, _) = v.grid.run(&v.src, &mut v.text, 0, 5);
    let brk = "first line".len();
    assert_eq!((run.style_at(0), run.style_at(brk), run.style_at(brk + 3)), (Some((face, 0)), Some((face, 1)), Some((face, 0))));
    let xs = |a: usize, b: usize| x + run.x_of(a, note.len()).ceil() as i32 + 1..x + run.x_of(b, note.len()).floor() as i32 - 1;
    let (text, mark) = (xs(0, brk), xs(brk, brk + 3));
    assert!(x + run.width() as i32 <= w as i32, "the note shows");
    assert!(brightest(&px, w, text, band(0)) > faint, "the text is in the cell's colour");
    assert!(brightest(&px, w, mark, band(0)) <= faint, "the break is faint");

    // Row 1's value: "0x89504E470D0A1A0A… 2,048 bytes".
    let value = "0x89504E470D0A1A0A\u{2026} 2,048 bytes";
    let space = value.find(' ').unwrap();
    let x = left(&v.grid, 6);
    let (run, kind) = v.grid.run(&v.src, &mut v.text, 1, 6);
    assert_eq!(kind, CellKind::Binary);
    assert_eq!((run.style_at(0), run.style_at(space + 1)), (Some((Face::MonoSmall, 0)), Some((Face::Small, 1))));
    let xs = |a: usize, b: usize| x + run.x_of(a, value.len()).ceil() as i32 + 1..x + run.x_of(b, value.len()).floor() as i32 - 1;
    let (hex, size) = (xs(0, space), xs(space, value.len()));
    assert!(size.end <= w as i32, "the value shows whole");
    assert!(brightest(&px, w, hex, band(1)) > faint, "the hex is in the binary colour");
    assert!(brightest(&px, w, size, band(1)) <= faint, "the size is faint");

    // A plain cell is in one face.
    let (run, _) = v.grid.run(&v.src, &mut v.text, 3, 5);
    assert!(!run.is_styled());
}
