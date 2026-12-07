//! Offscreen snapshots of every widget in its main states, in the built-in dark theme, a light
//! one (Catppuccin Latte) and the dark one at scale 2. Written to `$KVERO_SNAPSHOT_DIR` (default
//! `$TMPDIR/kvero-widget-snapshots`) as PPM files, to be looked at:
//! `cargo test -p kvero-ui widget_snapshots -- --ignored`.

use super::*;
use crate::canvas::Canvas;
use crate::theme::LATTE;
use crate::window::ppm;
use std::path::PathBuf;

/// One rendering: its theme, scale and text system, and a host for the widgets.
pub(super) struct Shot {
    pub text: Text,
    pub theme: Theme,
    pub scale: f32,
    pub host: MemoryHost,
    pub now: Instant,
}

impl Shot {
    pub fn ui(&mut self) -> Ui<'_> {
        Ui { text: &mut self.text, theme: &self.theme, scale: self.scale, now: self.now, glide: false }
    }

    /// A rect given in logical pixels.
    pub fn r(&self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        let s = |v: i32| (v as f32 * self.scale).round() as i32;
        Rect::new(s(x), s(y), s(w), s(h))
    }

    /// Hands `input` to a widget's handler with this shot's ui and host.
    pub fn send<A>(&mut self, handle: impl FnOnce(&mut Ui, &mut MemoryHost) -> Reply<A>) -> Reply<A> {
        let mut ui = Ui { text: &mut self.text, theme: &self.theme, scale: self.scale, now: self.now, glide: false };
        handle(&mut ui, &mut self.host)
    }
}

pub(super) fn dir() -> PathBuf {
    let dir = std::env::var_os("KVERO_SNAPSHOT_DIR").map_or_else(|| std::env::temp_dir().join("kvero-widget-snapshots"), PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Renders `scene` into a `w`x`h` (logical) image per variant, as `<name>-<variant>.ppm`.
/// `scene` sets its widgets up and draws them; it is called once per variant with a fresh
/// shot, and may draw several frames (the last one is kept). The images are drawn in the fonts
/// installed here; without any there is nothing to draw, and the snapshot is skipped.
pub(super) fn snap(name: &str, w: i32, h: i32, scene: impl Fn(&mut Shot, &mut Canvas)) {
    for (variant, theme, scale) in [("dark", Theme::default(), 1.0), ("light", Theme::of(LATTE), 1.0), ("dark-2x", Theme::default(), 2.0)] {
        let Some(text) = Text::for_test(14.0 * scale) else { return };
        let mut shot = Shot { text, theme, scale, host: MemoryHost::default(), now: Instant::now() };
        let (pw, ph) = ((w as f32 * scale) as i32, (h as f32 * scale) as i32);
        let mut buf = vec![0u32; (pw * ph) as usize];
        let mut c = Canvas::new(&mut buf, pw, ph);
        scene(&mut shot, &mut c);
        std::fs::write(dir().join(format!("{name}-{variant}.ppm")), ppm(&buf, pw as u32, ph as u32)).unwrap();
    }
}

/// Fills the canvas with the theme's background.
pub(super) fn clear(shot: &Shot, c: &mut Canvas) {
    let (w, h) = (c.width(), c.height());
    c.reset_clip();
    c.fill(Rect::new(0, 0, w, h), shot.theme.bg);
}

/// A caption over a state, in the dim colour.
pub(super) fn caption(shot: &mut Shot, c: &mut Canvas, x: i32, y: i32, s: &str) {
    let at = (((x as f32) * shot.scale) as i32, ((y as f32) * shot.scale) as i32);
    let color = shot.theme.fg_muted;
    shot.text.draw(c, at, s, Face::Sans, color, i32::MAX / 2);
}

#[test]
#[ignore]
fn widget_snapshots() {
    textfield_scene();
    editor_scene();
    tree_scene();
    tabs_scene();
    menu_scene();
    sidebar_text_scene();
    palette_scene();
    form_scene();
    dialog_scene();
    card_scene();
    statusbar_scene();
    splitter_scene();
    tooltip_scene();
    bidi_text_scene();
    eprintln!("snapshots in {}", dir().display());
}

fn textfield_scene() {
    use super::textfield::{Pos, TextField};
    snap("textfield", 460, 440, |s, c| {
        clear(s, c);
        let mut fields: Vec<(TextField, Rect, &str)> = Vec::new();
        // Empty, with its placeholder.
        let mut f = TextField::single_line();
        f.set_placeholder("Filter rows…");
        fields.push((f, s.r(20, 30, 420, 32), "empty, placeholder"));
        // Focused, with text and the caret in it.
        let mut f = TextField::single_line();
        f.set_text("Grüße aus Zürich, 東京 und القاهرة");
        f.set_cursor(Pos::new(0, 6));
        fields.push((f, s.r(20, 90, 420, 32), "focused, caret"));
        // A selection.
        let mut f = TextField::single_line();
        f.set_text("db.example.internal:5432");
        f.select(Pos::new(0, 3), Pos::new(0, 10));
        fields.push((f, s.r(20, 150, 420, 32), "selection"));
        // A password.
        let mut f = TextField::single_line();
        f.set_password(true);
        f.set_text("correct horse");
        fields.push((f, s.r(20, 210, 200, 32), "password"));
        // Multi-line, with a selection over lines.
        let mut f = TextField::multi_line();
        f.set_text("SELECT id, name\n  FROM customers\n WHERE city = 'Zürich'\n   AND active");
        f.select(Pos::new(1, 2), Pos::new(2, 6));
        fields.push((f, s.r(20, 270, 420, 100), "multi-line, selection"));
        let n = fields.len();
        for (i, (f, r, _)) in fields.iter_mut().enumerate() {
            if i == 1 || i == n - 1 {
                f.set_focused(&mut s.host, true);
            }
            let mut ui = s.ui();
            f.draw(c, &mut ui, *r);
        }
        // A preedit in the focused field: drawn underlined at the caret.
        let (f, r, _) = &mut fields[1];
        s.send(|ui, host| f.handle(ui, host, &Input::Ime(Ime::Preedit("にほんご".into(), Some((6, 6))))));
        clear_rect(s, c, *r);
        let mut ui = s.ui();
        f.draw(c, &mut ui, *r);
        for (f, r, label) in &fields {
            let _ = f;
            let y = (r.y as f32 / s.scale) as i32 - 20;
            caption(s, c, 20, y, label);
        }
        // A short single-line field with long text: scrolled to the caret at its end.
        let mut f = TextField::single_line();
        f.set_text("a value far too long for the little field it sits in");
        f.set_focused(&mut s.host, true);
        let r = s.r(240, 210, 200, 32);
        let mut ui = s.ui();
        f.draw(c, &mut ui, r);
        f.draw(c, &mut ui, r);
        caption(s, c, 240, 190, "scrolled to the caret");
        let _ = s.r(0, 0, 0, 0);
        caption(s, c, 20, 390, "preedit にほんご in the second field");
    });
}

/// Lines that mix directions, as labels and in a focused field with the caret inside the
/// number: right-to-left lines that start with digits or Latin draw them at their right end.
fn bidi_text_scene() {
    use super::textfield::{Pos, TextField};
    snap("bidi-text", 360, 290, |s, c| {
        clear(s, c);
        let lines = ["26 שלום", "123 مرحبا", "(26) שלום", "שלום 26 עולם", "26 abc שלום 12 עולם x", "\u{2066}abc\u{2069} שלום"];
        let fg = s.theme.fg;
        for (k, line) in lines.iter().enumerate() {
            let at = s.r(20, 14 + 28 * k as i32, 0, 0);
            s.text.draw(c, (at.x, at.y), line, Face::Sans, fg, i32::MAX / 2);
        }
        let mut f = TextField::single_line();
        f.set_text("26 שלום");
        f.set_cursor(Pos::new(0, 1));
        f.set_focused(&mut s.host, true);
        let r = s.r(20, 210, 320, 32);
        let mut ui = s.ui();
        f.draw(c, &mut ui, r);
        caption(s, c, 20, 250, "a field, the caret between 2 and 6");
    });
}

fn clear_rect(s: &Shot, c: &mut Canvas, r: Rect) {
    c.fill(r.inset(-2, -2), s.theme.bg);
}

fn editor_scene() {
    use super::editor::tests::Toy;
    use super::editor::{CompletionItem, Editor, Highlighter};
    use super::textfield::Pos;
    let src = "-- Orders per customer, this year\nSELECT c.name, count(o.id) AS orders, sum(o.total)\n  FROM customers c\n  JOIN orders o ON o.customer_id = c.id\n /* only the open ones\n    and not the archived */\n WHERE o.state = 'open'\n   AND o.created_at >= '2026-01-01'\n GROUP BY c.name\n ORDER BY orders DESC;\n\nSELECT * FROM cu";
    let make = |s: &mut Shot| {
        let mut ed = Editor::new();
        ed.set_highlighter(Some(Highlighter::new(Toy { lexed: Default::default() })));
        ed.set_text(src);
        ed.set_focused(&mut s.host, true);
        ed
    };
    snap("editor", 640, 420, |s, c| {
        clear(s, c);
        let mut ed = make(s);
        // The caret in "cu", the popup open with items.
        ed.set_error(src.find("o.state").unwrap()..src.find("o.state").unwrap() + 7, "column o.state does not exist");
        let end = ed.field().end();
        ed.field_mut().set_cursor(end);
        let r = s.r(0, 0, 640, 420);
        let mut ui = s.ui();
        ed.draw(c, &mut ui, r);
        ed.open_completion(
            vec![
                CompletionItem::new("customers", "table"),
                CompletionItem::new("customer_notes", "table"),
                CompletionItem::new("current_orders", "view"),
                CompletionItem::new("cume_dist", "function"),
            ]
            .into(),
        );
        let mut ui = s.ui();
        ed.draw(c, &mut ui, r);
    });
    snap("editor-selection", 640, 200, |s, c| {
        clear(s, c);
        let mut ed = make(s);
        ed.field_mut().select(Pos::new(2, 2), Pos::new(5, 10));
        let r = s.r(0, 0, 640, 200);
        let mut ui = s.ui();
        ed.draw(c, &mut ui, r);
    });
    snap("editor-large", 640, 200, |s, c| {
        clear(s, c);
        let mut ed = make(s);
        let big: String = (0..10_000).map(|i| format!("SELECT col_{i}, 'value {i}' FROM t{} WHERE id = {i}; -- row {i}\n", i % 7)).collect();
        ed.set_text(&big);
        let r = s.r(0, 0, 640, 200);
        let mut ui = s.ui();
        ed.draw(c, &mut ui, r);
        ed.field_mut().set_cursor(Pos::new(9_996, 12));
        let mut ui = s.ui();
        ed.draw(c, &mut ui, r);
    });
}

fn move_to(s: &Shot, x: f64, y: f64) -> Input {
    Input::PointerMove { x: x * s.scale as f64, y: y * s.scale as f64 }
}

fn key(k: crate::window::NamedKey) -> Input {
    Input::named(k, crate::window::ModifiersState::empty())
}

fn tree_scene() {
    use super::tree::{Node, Tree};
    snap("tree", 360, 330, |s, c| {
        clear(s, c);
        let mut tree = Tree::new();
        tree.set_roots(vec![
            Node::lazy(1, "erp", "database"),
            Node::lazy(2, "erp_archive", "database"),
            Node::lazy(3, "reporting", "database"),
            Node::lazy(4, "master", "database"),
        ]);
        tree.expand(1);
        tree.set_children(1, vec![Node::lazy(10, "dbo", "schema"), Node::lazy(11, "sales", "schema")]);
        tree.expand(10);
        tree.set_children(
            10,
            vec![
                Node::lazy(100, "Customers", "12,042 rows"),
                Node::lazy(101, "Orders", "1.2M rows"),
                Node::lazy(102, "OrderLines_with_a_long_name_for_cutting", "8.9M rows"),
            ],
        );
        tree.expand(101);
        tree.set_children(101, vec![Node::leaf(1010, "id", "int"), Node::leaf(1011, "customer_id", "int"), Node::leaf(1012, "created_at", "datetime2")]);
        tree.expand(11);
        tree.expand(3);
        tree.set_failed(3, "permission denied for database reporting");
        tree.select(1011, s.now);
        tree.set_focused(&mut s.host, true);
        caption(s, c, 10, 8, "loaded, loading (sales), failed (reporting)");
        let r = s.r(10, 30, 340, 290);
        let mut ui = s.ui();
        tree.draw(c, &mut ui, r);
    });
}

fn tabs_scene() {
    use super::tabs::{Tab, Tabs};
    snap("tabs", 760, 150, |s, c| {
        clear(s, c);
        let t = s.theme.clone();
        let h = Tabs::height(&s.ui());
        let mut tabs = Tabs::new();
        tabs.set_tabs(vec![
            Tab { env: Some(t.prod), running: true, elapsed: Some("3.2 s".into()), detail: "ACME ERP prod".into(), ..Tab::new("orders") },
            Tab { env: Some(t.staging), modified: true, detail: "ACME ERP test".into(), ..Tab::new("customers") },
            Tab { env: Some(t.dev), detail: "shop-pg".into(), ..Tab::new("untitled") },
            Tab { modified: true, ..Tab::new("Local") },
            Tab::new("a query tab with a long title"),
        ]);
        tabs.set_active(0);
        let r = Rect::new(0, s.r(0, 26, 0, 0).y, c.width(), h);
        let mut ui = s.ui();
        tabs.draw(c, &mut ui, r);
        // Hover the third tab: its close button shows.
        let hover = move_to(s, 360.0, 26.0 + h as f64 / s.scale as f64 / 2.0);
        s.send(|ui, host| tabs.handle(ui, host, &hover));
        caption(s, c, 10, 6, "prod running and active, test modified, hover on shop-pg, Local modified");
        let mut ui = s.ui();
        tabs.draw(c, &mut ui, r);
        c.fill(Rect::new(0, r.bottom(), c.width(), s.r(0, 0, 0, 14).h), s.theme.bg);
        // Overflowing: twelve tabs in the same width.
        let mut many = Tabs::new();
        many.set_tabs((0..12).map(|i| Tab { env: (i % 3 == 0).then_some(t.prod), ..Tab::new(&format!("Query {i}")) }).collect());
        many.set_active(6);
        let r2 = Rect::new(0, s.r(0, 100, 0, 0).y, c.width(), h);
        caption(s, c, 10, 80, "twelve tabs overflowing, the active one (Query 6) in view");
        let mut ui = s.ui();
        many.draw(c, &mut ui, r2);
    });
}

fn menu_scene() {
    use super::menu::{Entry, Menu, MenuItem};
    snap("menu", 420, 300, |s, c| {
        clear(s, c);
        caption(s, c, 10, 8, "opened near the right edge: flips left");
        let entries = vec![
            Entry::Item(MenuItem::new("Copy", "Ctrl+C"), ()),
            Entry::Item(MenuItem::new("Copy with headers", "Ctrl+Shift+C"), ()),
            Entry::Item(MenuItem::new("Copy as SQL list", ""), ()),
            Entry::Separator,
            Entry::Item(MenuItem::new("Paste", "Ctrl+V").disabled(), ()),
            Entry::Separator,
            Entry::Item(MenuItem::new("Show NULL as text", "").checked(true), ()),
            Entry::Item(MenuItem::new("Wrap long values", "").checked(false), ()),
        ];
        let at = s.r(400, 40, 0, 0);
        let mut m = Menu::new(entries, (at.x, at.y));
        let area = Rect::new(0, 0, c.width(), c.height());
        let mut ui = s.ui();
        m.draw(c, &mut ui, area);
        let r = m.rect();
        let hover = Input::PointerMove { x: (r.x + r.w / 2) as f64, y: (r.y + s.r(0, 0, 0, 5 + 28 + 14).h) as f64 };
        s.send(|ui, host| m.handle(ui, host, &hover));
        clear(s, c);
        caption(s, c, 10, 8, "opened near the right edge: flips left; hover on the second item");
        let mut ui = s.ui();
        m.draw(c, &mut ui, area);
    });
}

fn palette_scene() {
    use super::palette::{Palette, PaletteItem};
    snap("palette", 720, 480, |s, c| {
        clear(s, c);
        // Something behind it, dimmed.
        for i in 0..12 {
            caption(s, c, 20, 20 + i * 36, &format!("SELECT * FROM table_{i} WHERE id = {i};"));
        }
        let t = s.theme.clone();
        let items = vec![
            PaletteItem { color: Some(t.red), ..PaletteItem::new("ACME ERP prod", "mssql · erp · via acme-jump") },
            PaletteItem { color: Some(t.yellow), ..PaletteItem::new("ACME ERP test", "mssql · erp · via acme-jump") },
            PaletteItem::new("Erpel reporting", "postgres · reporting"),
            PaletteItem { color: Some(t.green), ..PaletteItem::new("shop-pg", "postgres · shop") },
            PaletteItem::new("Local", "sqlite"),
            PaletteItem::new("perf-replica", "mysql · metrics"),
        ];
        let mut p = Palette::new(items, "Connect to…");
        p.set_focused(&mut s.host, true);
        for ch in ["e", "r", "p"] {
            s.send(|ui, host| p.handle(ui, host, &Input::typed(ch)));
        }
        s.send(|ui, host| p.handle(ui, host, &key(crate::window::NamedKey::ArrowDown)));
        let win = Rect::new(0, 0, c.width(), c.height());
        let mut ui = s.ui();
        p.draw(c, &mut ui, win);
    });
}

/// Draws a form on its own into `r`: its fields, its buttons under them at the right, and an
/// open choice over everything.
fn draw_form(f: &mut super::form::Form<()>, c: &mut Canvas, ui: &mut Ui, r: Rect) {
    let was = c.narrow_clip(r);
    let h = f.draw_fields(c, ui, r);
    f.draw_buttons(c, ui, Rect::new(r.x, r.y + h + ui.px(crate::metrics::GROUP_GAP), r.w, ui.px(crate::metrics::CONTROL.least)), |_| true);
    c.set_clip(was);
    f.draw_menu(c, ui);
}

fn form_scene() {
    use super::form::Form;
    snap("form", 560, 600, |s, c| {
        clear(s, c);
        let mut f = Form::new();
        let name = f.add_text("Name", "ACME ERP prod");
        f.add_choice("Engine", &["MSSQL", "MySQL / MariaDB", "PostgreSQL", "SQLite"], 0);
        let host = f.add_text("Host", "10.0.4.12");
        let port = f.add_number("Port", Some(14335));
        f.add_text("Database", "erp");
        let user = f.add_text("User", "");
        f.set_placeholder(user, "report");
        f.add_password("Password");
        f.add_checkbox("Read only", true);
        f.add_button("Test", ButtonKind::Normal, ());
        f.add_button("Cancel", ButtonKind::Normal, ());
        f.add_button("Save", ButtonKind::Primary, ());
        f.set_message(host, Some("As seen from the SSH host acme-jump"), false);
        f.set_message(port, Some("Ports go up to 65535"), true);
        f.set_focused(&mut s.host, true);
        f.focus_field(&mut s.host, name);
        let r = s.r(20, 20, 520, 420);
        let mut ui = s.ui();
        draw_form(&mut f, c, &mut ui, r);
    });
    snap("form-choice-open", 560, 260, |s, c| {
        clear(s, c);
        let mut f = Form::new();
        f.add_text("Name", "shop-pg");
        let engine = f.add_choice("Engine", &["MSSQL", "MySQL / MariaDB", "PostgreSQL", "SQLite"], 2);
        f.add_number("Port", Some(5432));
        f.add_button("Save", ButtonKind::Primary, ());
        f.set_focused(&mut s.host, true);
        f.focus_field(&mut s.host, engine);
        let r = s.r(20, 20, 520, 220);
        let mut ui = s.ui();
        draw_form(&mut f, c, &mut ui, r);
        s.send(|ui, host| f.handle(ui, host, &key(crate::window::NamedKey::Space)));
        clear(s, c);
        let mut ui = s.ui();
        draw_form(&mut f, c, &mut ui, r);
    });
}

fn dialog_scene() {
    use super::dialog::Body;
    use super::form::Form;
    use super::form_dialog::FormDialog;
    snap("dialog", 620, 360, |s, c| {
        clear(s, c);
        for i in 0..9 {
            caption(s, c, 20, 20 + i * 36, &format!("SELECT * FROM table_{i};"));
        }
        let mut form = Form::new();
        form.add_button("Cancel", ButtonKind::Normal, ());
        form.add_button("Trust and connect", ButtonKind::Primary, ());
        let message = "Its fingerprint is SHA256:p2QAMXNIC1TJYWeIOttrVc98/R1BUFWu3/LiyKgUfQM (ED25519). Compare it with the one your administrator gave you before you trust it.";
        let mut d = FormDialog::message("The host key of jump.acme.example is not known", Body::text(message), form);
        d.set_focused(&mut s.host, true);
        let win = Rect::new(0, 0, c.width(), c.height());
        let mut ui = s.ui();
        d.draw(c, &mut ui, win);
    });
}

fn card_scene() {
    use super::card::{Card, Fact, code_lines};
    use super::editor::{Class, Span};
    let sql = "SELECT c.name, count(*) AS orders\n  FROM customers c\n  JOIN orders o ON o.cust = c.id AND o.state IN ('open', 'paid', 'shipped') AND o.created_at >= date '2026-01-01'\n GROUP BY c.name;\nSELECT 1";
    let spans = |l: &str| -> Vec<Span> {
        l.match_indices(|ch: char| ch.is_ascii_uppercase()).map(|(i, _)| Span { start: i, end: (i + 1).min(l.len()), class: Class::Keyword }).collect()
    };
    let make = |s: &Shot, armed: bool, plan: bool| {
        let mut card = Card::<()>::new(if plan { "An MCP client asks for a plan on Shop prod" } else { "An MCP client asks to run on Shop dev" }, s.now);
        if plan {
            card.tag = Some("plan only".into());
        }
        card.facts.push(Fact { label: "From".into(), value: "~/work/shop-backend".into(), pill: None });
        card.facts.push(Fact {
            label: "On".into(),
            value: if plan { "Shop prod · prod" } else { "Shop dev · dev" }.into(),
            pill: Some(if plan { s.theme.red } else { s.theme.green }),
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
            card.arm(s.now + std::time::Duration::from_secs(1));
        }
        card
    };
    for (name, armed, plan) in [("card", true, false), ("card-not-armed", false, false), ("card-plan-only", true, true)] {
        snap(name, 760, 680, |s, c| {
            clear(s, c);
            let mut card = make(s, armed, plan);
            card.set_focused(&mut s.host, true);
            let win = Rect::new(0, 0, c.width(), c.height());
            let mut ui = s.ui();
            card.draw(c, &mut ui, win);
        });
    }
}

fn statusbar_scene() {
    use super::statusbar::{Segment, StatusBar};
    snap("statusbar", 760, 110, |s, c| {
        clear(s, c);
        let t = s.theme.clone();
        let h = StatusBar::<()>::height(&s.ui());
        let segs: Vec<Segment> = vec![
            Segment::left("prod").block(t.prod.solid()),
            Segment::left("ACME ERP prod").colored(t.fg),
            Segment::left("erp"),
            Segment::left("via acme-jump").dot(t.ok),
            Segment::left("transaction open").dot(t.warn),
            Segment::right("1,204 rows").mono(),
            Segment::right("38 ms").mono(),
        ];
        let mut bar = StatusBar::new(segs.clone());
        caption(s, c, 10, 6, "wide");
        let r = Rect::new(0, s.r(0, 26, 0, 0).y, c.width(), h);
        let mut ui = s.ui();
        bar.draw(c, &mut ui, r);
        caption(s, c, 10, 60, "narrow: the left side is cut");
        let mut narrow = StatusBar::new(segs);
        let r = Rect::new(0, s.r(0, 80, 0, 0).y, s.r(0, 0, 380, 0).w, h);
        let mut ui = s.ui();
        narrow.draw(c, &mut ui, r);
    });
}

/// The sidebar's quiet text (section labels, a group, a hint) on its panel, in the colour it
/// had (`faint`) and in `sidebar_note`, beside names in the text colour.
fn sidebar_text_scene() {
    snap("sidebar-text", 560, 230, |s, c| {
        clear(s, c);
        let t = s.theme.clone();
        for (k, (label, quiet)) in [("faint (before)", t.fg_faint), ("sidebar_note", t.fg_muted)].into_iter().enumerate() {
            let side = s.r(10 + k as i32 * 275, 30, 260, 190);
            caption(s, c, 10 + k as i32 * 275, 8, label);
            c.fill(side, t.chrome);
            let ui = s.ui();
            let (x, row) = (side.x + ui.px(14.0), ui.px(26.0));
            let mut y = side.y + ui.px(8.0);
            let rows: [(&str, &str, u32); 6] = [
                ("CONNECTIONS", "", quiet),
                ("shop-pg", "postgres", t.fg),
                ("— ACME", "", quiet),
                ("ACME ERP prod", "sqlite", t.fg),
                ("LOCAL", "", quiet),
                ("Ctrl+Shift+P pins a result here", "", quiet),
            ];
            for (name, kind, color) in rows {
                ui.text.draw(c, (x, y), name, Face::Sans, color, side.w - ui.px(28.0));
                if !kind.is_empty() {
                    let w = ui.text.measure(kind, Face::Sans).ceil() as i32;
                    ui.text.draw(c, (side.right() - ui.px(14.0) - w, y), kind, Face::Sans, t.fg_muted, w + 1);
                }
                y += row;
            }
        }
    });
}

fn splitter_scene() {
    use super::splitter::{Split, Splitter};
    snap("splitter", 520, 240, |s, c| {
        clear(s, c);
        let t = s.theme.clone();
        let r = s.r(10, 30, 500, 200);
        let mut cols = Splitter::new(Split::Columns, 160.0, 120.0, 200.0);
        let (side, main) = cols.layout(r, s.scale);
        c.fill(side, t.chrome);
        let mut rows = Splitter::new(Split::Rows, 90.0, 60.0, 60.0);
        let (top, bottom) = rows.layout(main, s.scale);
        c.fill(top, t.bg);
        c.fill(bottom, t.chrome);
        let l = rows.line();
        let hover = Input::PointerMove { x: (l.x + 40) as f64, y: l.y as f64 };
        s.send(|ui, host| rows.handle(ui, host, &hover));
        caption(s, c, 10, 8, "columns at rest; rows hovered (lit)");
        let mut ui = s.ui();
        cols.draw(c, &mut ui, r);
        rows.draw(c, &mut ui, main);
        let (sx, sy) = (side.x + ui.px(10.0), side.y + ui.px(10.0));
        ui.text.draw(c, (sx, sy), "sidebar", Face::Sans, t.fg_muted, side.w);
        ui.text.draw(c, (top.x + ui.px(10.0), top.y + ui.px(10.0)), "editor", Face::Sans, t.fg_muted, top.w);
        ui.text.draw(c, (bottom.x + ui.px(10.0), bottom.y + ui.px(10.0)), "results", Face::Sans, t.fg_muted, bottom.w);
    });
}

fn tooltip_scene() {
    use super::tooltip::Tooltip;
    snap("tooltip", 420, 200, |s, c| {
        clear(s, c);
        caption(s, c, 10, 8, "below the pointer; near the bottom-right corner it moves in");
        let win = Rect::new(0, 0, c.width(), c.height());
        let mut tip = Tooltip::new();
        let p = s.r(40, 40, 0, 0);
        tip.show_at(p.x as f64, p.y as f64, "customer_orders_archive_2024_final\ntable · 1,204,331 rows · dbo");
        let mut ui = s.ui();
        tip.draw(c, &mut ui, win);
        let mut corner = Tooltip::new();
        let q = s.r(400, 190, 0, 0);
        corner.show_at(q.x as f64, q.y as f64, "Cancel the running query (Esc)");
        let mut ui = s.ui();
        corner.draw(c, &mut ui, win);
    });
}
