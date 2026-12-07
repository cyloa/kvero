//! Offscreen measurements of the history palette (Ctrl+R, bug B71) with a history at
//! its default limit of 64 MB: 2,000 statements of 32 KB, or 1,023 of 64 KB, each one different,
//! all on one connection, one of them with `zqxneedle` near its end. For each: how long the
//! palette takes to open (the median of three opens, the file in the OS's cache), how much more
//! memory the process holds while it is open, and what a key costs: the keys of `select`, typed
//! one at a time, and of `zqxneedle`, which only the one statement holds, past its line. A key
//! is timed on the window's thread (the query set and the search asked for), and until its
//! results are complete, the matches past the line included. No window is opened.
//!
//! `cargo run --release -p kvero --example measure_history`, or with `32` or `64` for one
//! of the two histories. Each is filled and measured in processes of their own.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use kvero::connections::Connections;
use kvero::history::HistoryView;
use kvero_engine::{History, HistoryLimits, HistorySource, NewHistoryEntry};
use kvero_ui::theme::Theme;

const KB: usize = 1024;
const MB: f64 = 1024.0 * 1024.0;

fn rss() -> f64 {
    kvero_platform::memory::rss().unwrap_or(0) as f64 / MB
}

/// Statement `i`, `size` bytes of SQL, with the needle near the end of statement `needle`.
fn statement(i: usize, size: usize, needle: usize) -> String {
    let mut s = format!("SELECT o.id, o.customer_id, o.total, c.name AS customer_{i}\nFROM orders o JOIN customers c ON c.id = o.customer_id\nWHERE o.id IN (");
    let mut k = 0usize;
    while s.len() < size - 64 {
        if k > 0 {
            s.push_str(", ");
        }
        s.push_str(&format!("{}", i * 100_003 + k * 7));
        k += 1;
    }
    s.push_str(if i == needle { ")\n  AND c.name = 'zqxneedle'" } else { ")\n  AND c.name = 'someone'" });
    s
}

fn fill(path: &Path, count: usize, size: usize) {
    let mut h = History::open(path, HistoryLimits::default()).unwrap();
    for i in 0..count {
        h.record(&NewHistoryEntry {
            time: SystemTime::now(),
            connection: "a".into(),
            dialect: kvero_core::driver::Engine::Sqlite,
            sql: statement(i, size, count / 2),
            duration: Duration::from_millis(12),
            rows: 3,
            error: None,
            source: HistorySource::User,
            range: None,
        })
        .unwrap();
    }
    assert_eq!(h.len().unwrap(), count as u64, "the history keeps them all");
}

/// Sets the query as a key does and waits until its results are complete: how long the
/// window's thread took, and how long until the results were complete.
fn key(v: &mut HistoryView, query: &str) -> (Duration, Duration) {
    let t = Instant::now();
    v.palette.set_query(query);
    v.ask();
    let window = t.elapsed();
    while v.searching() {
        std::thread::sleep(Duration::from_micros(200));
        v.poll();
    }
    (window, t.elapsed())
}

fn probe(count: usize, size: usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    // Filled by a process of its own, so that the memory it took is not counted here.
    let exe = std::env::current_exe().unwrap();
    assert!(std::process::Command::new(&exe).args(["fill", &count.to_string(), &size.to_string()]).arg(&path).status().unwrap().success());
    let conns = Connections::load(dir.path().join("connections.toml"), None, None);
    let theme = Theme::default();
    let open = || HistoryView::open(&path, Some(("a", "A")), &conns, &theme, SystemTime::now()).unwrap();
    // Once to bring the file into the OS's cache, and to see the memory it holds, then three
    // times measured.
    let before = rss();
    let v = open();
    let held = rss() - before;
    drop(v);
    let mut opens = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let v = open();
        opens.push(t.elapsed());
        drop(v);
    }
    opens.sort();
    let mut v = open();
    println!("{count} statements of {} KB ({:.1} MB):", size / KB, (count * size) as f64 / MB);
    println!("  open: median {:?} (of {:?})", opens[1], opens);
    println!("  memory: {held:.1} MB more while open");
    for word in ["select", "zqxneedle"] {
        let times: Vec<(Duration, Duration)> = (1..=word.len()).map(|n| key(&mut v, &word[..n])).collect();
        let found = v.palette.results().count();
        v.palette.set_query("");
        let mean = |f: fn(&(Duration, Duration)) -> Duration| times.iter().map(f).sum::<Duration>() / times.len() as u32;
        let max = |f: fn(&(Duration, Duration)) -> Duration| times.iter().map(f).max().unwrap_or_default();
        println!(
            "  `{word}`, a key: window's thread {:?} on average, {:?} at most; complete after {:?} on average, {:?} at most; {found} found",
            mean(|t| t.0),
            max(|t| t.0),
            mean(|t| t.1),
            max(|t| t.1)
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        None => {
            for v in ["32", "64"] {
                assert!(std::process::Command::new(std::env::current_exe().unwrap()).arg(v).status().unwrap().success(), "{v}");
            }
        }
        Some("fill") => fill(Path::new(&args[4]), args[2].parse().unwrap(), args[3].parse().unwrap()),
        Some("32") => probe(2000, 32 * KB),
        Some("64") => probe(1023, 64 * KB),
        Some(other) => panic!("no history {other:?}: 32 or 64"),
    }
}
