//! Numbers, sizes and times as the window shows them: row counts with thousands separators,
//! how long a query took or has been running, how large a value is, and how long ago something
//! happened. In one place so the status bar, the grid, the viewer and the sidebar never disagree
//! about how a number reads.
//!
//! Ages take the few characters a sidebar line or a palette row has room for: a pin's age, a
//! history entry's time. One set of steps (minutes, hours, days), so the two never disagree about
//! how old something is.

use std::borrow::Cow;
use std::time::{Duration, SystemTime};

use kvero_core::query::invisible;

/// `host:port`, an IPv6 address in brackets (`[fd00::7]:5432`), so the port cannot be read as
/// part of it.
pub fn host_port(host: &str, port: u16) -> String {
    format!("{}:{port}", bracketed(host))
}

/// `host` as it is written before a `:port` or a SQL Server `\INSTANCE`: an IPv6 address in
/// brackets, so that its colons are not read as the port's.
pub fn bracketed(host: &str) -> Cow<'_, str> {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]").into() } else { host.into() }
}

/// Text of someone else's (a server's) as it is safe to show: every character is either seen or
/// named. Line breaks stay, a tab and the other spaces are a plain space, and what does not show
/// as what it is (control characters, marks that turn the direction of the text around them,
/// invisible ones) is written out as `<U+202E>` and does nothing.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        let separator = matches!(c, '\u{2028}' | '\u{2029}');
        if c == '\n' {
            out.push(c);
        } else if c == '\t' || (c.is_whitespace() && !c.is_control() && !separator) {
            out.push(' ');
        } else if c.is_control() || separator || invisible(c) {
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// `1204` as `1,204`.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// A duration as the status bar shows it: `38 ms`, `1.24 s`, `2 min 5 s`.
pub fn duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.2} s", d.as_secs_f64())
    } else {
        format!("{} min {} s", ms / 60_000, (ms / 1000) % 60)
    }
}

/// A running query's time in whole seconds: the clock moves once a second, not as finely as
/// [`duration`] shows a finished one, so the window is drawn only once a second for it.
pub fn running_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { format!("{s} s") } else { format!("{} min {} s", s / 60, s % 60) }
}

/// `n` bytes as people read sizes: `512 bytes`, `1.2 KB`, `3.4 MB`.
pub fn size(n: usize) -> String {
    match n {
        0..1024 => format!("{n} byte{}", if n == 1 { "" } else { "s" }),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// How long before `now` `then` was, in its largest whole unit; `None` under a minute. A `then`
/// after `now` (a clock set back) is just now.
fn elapsed(then: SystemTime, now: SystemTime) -> Option<(u64, &'static str)> {
    let s = now.duration_since(then).unwrap_or(Duration::ZERO).as_secs();
    match s {
        0..60 => None,
        60..3600 => Some((s / 60, "min")),
        3600..86_400 => Some((s / 3600, "h")),
        _ => Some((s / 86_400, "d")),
    }
}

/// How old something is: `just now`, `12 min`, `3 h`, `2 d`.
pub fn age(then: SystemTime, now: SystemTime) -> String {
    match elapsed(then, now) {
        None => "just now".to_string(),
        Some((n, unit)) => format!("{n} {unit}"),
    }
}

/// How long ago something was: `just now`, `12 min ago`, `3 h ago`, `2 d ago`.
pub fn ago(then: SystemTime, now: SystemTime) -> String {
    match elapsed(then, now) {
        None => "just now".to_string(),
        Some((n, unit)) => format!("{n} {unit} ago"),
    }
}

/// What a query cost as the status line says it (Azure Monitor Logs' statistics): the server's
/// time, its CPU and the rows it scanned, what of them it reported; `None` when it reported none.
pub fn query_stats(s: &kvero_core::driver::QueryStats) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(d) = s.server {
        parts.push(format!("server {}", duration(d)));
    }
    if let Some(d) = s.cpu {
        parts.push(format!("CPU {}", duration(d)));
    }
    if let Some(n) = s.rows_scanned {
        parts.push(format!("{} row{} scanned", thousands(n), if n == 1 { "" } else { "s" }));
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a server sends shows as it is in any script, and what would not show, or would
    /// change how the rest shows, is named instead.
    #[test]
    fn hidden_characters_are_written_out() {
        for plain in ["Password: ", "Prüfcode für 日本 שלום", "one\ntwo", "a <b> & 1-3"] {
            assert_eq!(visible(plain), plain);
        }
        assert_eq!(visible("a\r\nb\tc\u{a0}d\u{3000}e"), "a\nb c d e");
        assert_eq!(visible("user\u{202e}resu"), "user<U+202E>resu");
        assert_eq!(visible("\u{1b}[2J\r\0\u{85}\u{7f}"), "<U+001B>[2J<U+000D><U+0000><U+0085><U+007F>");
        assert_eq!(visible("a\u{200b}b\u{2028}c\u{2066}d\u{feff}\u{e0041}"), "a<U+200B>b<U+2028>c<U+2066>d<U+FEFF><U+E0041>");
    }

    /// An IPv6 address is bracketed before its port, once.
    #[test]
    fn hosts_with_ports() {
        assert_eq!(host_port("::1", 5432), "[::1]:5432");
        assert_eq!(host_port("[::1]", 5432), "[::1]:5432");
        assert_eq!(host_port("10.0.0.5", 5432), "10.0.0.5:5432");
        assert_eq!(host_port("db.example", 1433), "db.example:1433");
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1204), "1,204");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(duration(Duration::from_millis(38)), "38 ms");
        assert_eq!(duration(Duration::from_millis(1240)), "1.24 s");
        assert_eq!(duration(Duration::from_secs(125)), "2 min 5 s");
        assert_eq!(running_duration(Duration::from_millis(999)), "0 s");
        assert_eq!(running_duration(Duration::from_millis(12_400)), "12 s");
        assert_eq!(running_duration(Duration::from_secs(125)), "2 min 5 s");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(2), "2 bytes");
    }

    #[test]
    fn query_statistics() {
        use kvero_core::driver::QueryStats;
        let s = QueryStats {
            server: Some(Duration::from_millis(420)),
            cpu: Some(Duration::from_millis(1500)),
            rows_scanned: Some(12_345),
            ..QueryStats::default()
        };
        assert_eq!(query_stats(&s).as_deref(), Some("server 420 ms, CPU 1.50 s, 12,345 rows scanned"));
        assert_eq!(query_stats(&QueryStats { rows_scanned: Some(1), ..QueryStats::default() }).as_deref(), Some("1 row scanned"));
        assert_eq!(query_stats(&QueryStats::default()), None);
    }

    /// Each step starts where the one before ends, and both texts take the same steps.
    #[test]
    fn age_and_ago_step_alike() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let at = |s: u64| t + Duration::from_secs(s);
        for (s, shown) in
            [(0, "just now"), (59, "just now"), (60, "1 min"), (3599, "59 min"), (3600, "1 h"), (86_399, "23 h"), (86_400, "1 d"), (10 * 86_400 + 5, "10 d")]
        {
            assert_eq!(age(t, at(s)), shown, "{s} s");
            let ago_shown = if shown == "just now" { shown.to_string() } else { format!("{shown} ago") };
            assert_eq!(ago(t, at(s)), ago_shown, "{s} s");
        }
        assert_eq!(age(at(100), t), "just now", "a time after now");
        assert_eq!(ago(at(100), t), "just now", "a time after now");
    }
}
