//! Offscreen measurements of the cell viewer (docs/dev/measurements.md) with values at its default
//! limit of 32 MB: 32 MB of JSON and of XML pretty-printed, the same JSON on one line as no
//! JSON, 32 MB of short lines, and 40 MB of JSON, cut. Each is a result's only cell, shown as the
//! window shows it (`CellViewer::show_cell`, then `poll` until the viewer's thread has it). For
//! each: what asking for it costs the window's thread, how long until it is ready, taking it in,
//! the first frame and the next, after End and Page Up, 40 px narrower, and selecting all and
//! copying; and how much more memory the process holds while it is shown, the value aside. Each
//! value is measured in a process of its own, so the memory of one is not reused for the next.
//! No window is opened: the frames are drawn into memory, 900 x 1400.
//!
//! `cargo run --release -p kvero --example measure_viewer`, or with the name of one value
//! (`json`, `xml`, `line`, `lines`, `over`).

use std::time::{Duration, Instant};

use kvero::viewer::{CellViewer, ViewerKey};
use kvero_core::driver::{Column, ColumnKind};
use kvero_core::result::{ChunkBuilder, ResultSet};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::{Input, MemoryHost, Ui};
use kvero_ui::window::{ModifiersState as M, NamedKey};

const MB: usize = 1024 * 1024;

fn json(target: usize) -> String {
    let mut s = String::from("[");
    let mut i = 0u64;
    while s.len() < target {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            r#"{{"id":{i},"name":"customer {i}","email":"c{i}@example.com","active":true,"score":{}.25,"tags":["a","bb","ccc"],"address":{{"street":"Main street {i}","zip":"{:05}","city":"Zürich"}},"note":null}}"#,
            i % 1000,
            i % 99999
        ));
        i += 1;
    }
    s.push(']');
    s
}

fn xml(target: usize) -> String {
    let mut s = String::from("<?xml version=\"1.0\"?><customers>");
    let mut i = 0u64;
    while s.len() < target {
        s.push_str(&format!(
            r#"<customer id="{i}"><name>customer {i}</name><email>c{i}@example.com</email><address zip="{:05}"><street>Main street {i}</street><city>Zürich</city></address></customer>"#,
            i % 99999
        ));
        i += 1;
    }
    s.push_str("</customers>");
    s
}

fn rss() -> f64 {
    kvero_platform::memory::rss().unwrap_or(0) as f64 / MB as f64
}

fn probe(label: &str, ui: &mut Ui, col: Column, value: &str) {
    let mut set = ResultSet::new(vec![col]);
    let mut rows = ChunkBuilder::new(1);
    rows.push_text(value);
    rows.end_row();
    set.push(rows.take().expect("a row"));
    let (w, h) = (900i32, 1400i32);
    let mut buf = vec![0u32; (w * h) as usize];
    let before = rss();
    let key = ViewerKey { tab: 1, run: None, set: 0, row: 0, col: 0, rows: 1 };
    let mut v = CellViewer::new();
    let t = Instant::now();
    v.show_cell(key, &set, 0, 0, 32 * MB);
    let ask = t.elapsed();
    let mut take = Duration::ZERO;
    while v.waiting() {
        std::thread::sleep(Duration::from_millis(1));
        let t = Instant::now();
        v.poll();
        take = t.elapsed();
    }
    let ready = t.elapsed();
    let s = v.shown().expect("shown");
    let note = format!("{:?} {} lines, {} paints, cut {:?}", s.format(), s.text.lines().count(), s.paints.len(), s.cut);
    let mut c = Canvas::new(&mut buf, w, h);
    let t = Instant::now();
    v.draw(&mut c, ui, Rect::new(0, 0, w, h));
    let first = t.elapsed();
    let t = Instant::now();
    v.draw(&mut c, ui, Rect::new(0, 0, w, h));
    let next = t.elapsed();
    let mut host = MemoryHost::default();
    let _ = v.handle(ui, &mut host, &Input::named(NamedKey::End, M::empty()));
    let t = Instant::now();
    v.draw(&mut c, ui, Rect::new(0, 0, w, h));
    let end = t.elapsed();
    let _ = v.handle(ui, &mut host, &Input::named(NamedKey::PageUp, M::empty()));
    let t = Instant::now();
    v.draw(&mut c, ui, Rect::new(0, 0, w, h));
    let page = t.elapsed();
    let t = Instant::now();
    v.draw(&mut c, ui, Rect::new(0, 0, w - 40, h));
    let resize = t.elapsed();
    let with = rss();
    let t = Instant::now();
    v.select_all();
    let copied = v.copy_text().map_or(0, |s| s.len());
    let copy = t.elapsed();
    drop(v);
    println!("{label} ({:.1} MB): {note}", value.len() as f64 / MB as f64);
    println!(
        "  window thread: asked in {ask:?}, taken in {take:?}; ready after {ready:?}; first frame {first:?}, next {next:?}, End {end:?}, Page Up {page:?}, resize {resize:?}, select all + copy {copy:?} ({:.1} MB)",
        copied as f64 / MB as f64
    );
    println!("  memory: {:.0} MB more while shown, the value aside", with - before);
}

const VALUES: [&str; 5] = ["json", "xml", "line", "lines", "over"];

fn main() {
    let Some(which) = std::env::args().nth(1) else {
        let exe = std::env::current_exe().unwrap();
        for v in VALUES {
            assert!(std::process::Command::new(&exe).arg(v).status().unwrap().success(), "{v}");
        }
        return;
    };
    let (mut text, theme) = (Text::new(14.0).unwrap(), Theme::default());
    let mut ui = Ui { text: &mut text, theme: &theme, scale: 1.0, now: Instant::now(), glide: false };
    let json_col = || Column::new("v", "jsonb", ColumnKind::Json);
    let text_col = || Column::new("v", "text", ColumnKind::Text);
    match which.as_str() {
        "json" => probe("JSON", &mut ui, json_col(), &json(32 * MB - 1024)),
        "xml" => probe("XML", &mut ui, Column::new("v", "xml", ColumnKind::Other), &xml(32 * MB - 1024)),
        // The JSON without its last bracket: no JSON, one line of 32 MB.
        "line" => {
            let j = json(32 * MB - 1024);
            probe("one line", &mut ui, text_col(), &j[..j.len() - 1]);
        }
        "lines" => {
            let lines: String = (0..32 * MB / 60).map(|i| format!("{i:>10} the quick brown fox jumps over the lazy dog\n")).collect();
            probe("short lines", &mut ui, text_col(), &lines);
        }
        "over" => probe("JSON over the limit", &mut ui, json_col(), &json(40 * MB)),
        other => panic!("no value {other:?}: one of {VALUES:?}"),
    }
}
