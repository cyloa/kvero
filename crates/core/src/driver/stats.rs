//! What the server says a query cost, as Azure Monitor Logs sends it with every answer
//! (`include-statistics`, PLAN-APPINSIGHTS section 3): the server's time and its wait in the
//! queue, CPU time, rows scanned and the bytes read from the caches. The result's status line
//! shows it after each run; many rows scanned for few returned is the hint to filter on time
//! first.

use std::time::Duration;

use serde_json::Value;

/// A query's cost as the server reported it. Each figure is `None` where the answer does not
/// carry it. The totals the answer also has (`rows.total`, `extents.total`) are left out: they
/// are those of Azure's shared table, not of the workspace, so a share scanned means nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryStats {
    /// How long the server worked on the query (`executionTime`).
    pub server: Option<Duration>,
    /// How long the query waited before it ran (`executionTimeBreakdown.queue`): five queries
    /// at once run, a sixth waits.
    pub queue: Option<Duration>,
    /// CPU time over all nodes (`resourceUsage.cpu.totalCpu`).
    pub cpu: Option<Duration>,
    /// Rows read to answer it (`inputDatasetStatistics.rows.scanned`).
    pub rows_scanned: Option<u64>,
    /// Bytes read from the hot cache (`resourceUsage.cache.shards.hot`): found there, and
    /// missed.
    pub hot_hit: Option<u64>,
    pub hot_miss: Option<u64>,
    /// The same of the cold cache, which is slower.
    pub cold_hit: Option<u64>,
    pub cold_miss: Option<u64>,
}

impl QueryStats {
    /// The answer's `statistics` object: `query` with the figures, and `enhancedStats` beside
    /// it with the time in the queue. Read leniently, as the render object is: what is missing
    /// or of another type is `None`, and a number may come as text. `None` when nothing of it
    /// could be read.
    pub fn from_json(v: &Value) -> Option<QueryStats> {
        let q = v.get("query");
        let at = |path: &[&str]| path.iter().try_fold(q?, |v, k| v.get(*k));
        let number = |path: &[&str]| at(path).and_then(as_f64);
        let count = |path: &[&str]| number(path).filter(|n| *n >= 0.0).map(|n| n as u64);
        let queue = v.get("enhancedStats").and_then(|e| e.get("executionTimeBreakdown")).and_then(|b| b.get("queue")).and_then(as_f64);
        let stats = QueryStats {
            server: number(&["executionTime"]).and_then(seconds),
            queue: queue.and_then(|ms| seconds(ms / 1000.0)),
            cpu: at(&["resourceUsage", "cpu", "totalCpu"]).and_then(Value::as_str).and_then(timespan),
            rows_scanned: count(&["inputDatasetStatistics", "rows", "scanned"]),
            hot_hit: count(&["resourceUsage", "cache", "shards", "hot", "hitbytes"]),
            hot_miss: count(&["resourceUsage", "cache", "shards", "hot", "missbytes"]),
            cold_hit: count(&["resourceUsage", "cache", "shards", "cold", "hitbytes"]),
            cold_miss: count(&["resourceUsage", "cache", "shards", "cold", "missbytes"]),
        };
        (stats != QueryStats::default()).then_some(stats)
    }
}

/// A number, also one sent as text.
fn as_f64(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|n| n.is_finite())
}

fn seconds(s: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(s).ok()
}

/// A .NET timespan in its `c` form, as KQL writes one: `[-][d.]hh:mm:ss[.fffffff]`. A negative
/// one is no duration, nor one too large for a [`Duration`]: the text comes from the server,
/// and arithmetic that overflowed on it would end the app.
fn timespan(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.starts_with('-') {
        return None;
    }
    let (clock, fraction) = match s.split_once('.') {
        // `d.hh:mm:ss`: the dot before the first colon is the day's.
        Some((head, rest)) if !head.contains(':') => {
            let (clock, fraction) = rest.split_once('.').map_or((rest, None), |(c, f)| (c, Some(f)));
            let days: u64 = head.parse().ok()?;
            return part(clock, fraction)?.checked_add(Duration::from_secs(days.checked_mul(86_400)?));
        }
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (s, None),
    };
    part(clock, fraction)
}

/// `hh:mm:ss` and the digits after its dot.
fn part(clock: &str, fraction: Option<&str>) -> Option<Duration> {
    let mut it = clock.split(':');
    let (h, m, sec): (u64, u64, u64) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    if it.next().is_some() || m > 59 || sec > 59 {
        return None;
    }
    let nanos = match fraction {
        None => 0,
        Some(f) if !f.is_empty() && f.len() <= 9 && f.bytes().all(|b| b.is_ascii_digit()) => f.parse::<u32>().ok()? * 10u32.pow(9 - f.len() as u32),
        Some(_) => return None,
    };
    // `Duration::new` panics where the nanoseconds would carry past the seconds' range.
    let secs = h.checked_mul(3600)?.checked_add(m * 60 + sec)?;
    Duration::from_secs(secs).checked_add(Duration::from_nanos(u64::from(nanos)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The figures of a real answer (A1's `q-data.json`): a query on `AppRequests` that read
    /// one extent from the hot cache.
    #[test]
    fn the_figures_of_an_answer() {
        let v: Value = serde_json::from_str(
            r#"{"query":{"executionTime":0.0140858,"resourceUsage":{"cache":{"shards":{"hot":{"hitbytes":373952,"missbytes":0,"retrievebytes":0},
            "cold":{"hitbytes":0,"missbytes":0,"retrievebytes":0},"bypassbytes":0}},"cpu":{"user":"00:00:00","kernel":"00:00:00","totalCpu":"00:00:00.1093750"}},
            "inputDatasetStatistics":{"extents":{"total":237,"scanned":1},"rows":{"total":251977145,"scanned":377208}}},
            "enhancedStats":{"executionTimeBreakdown":{"queue":12.5,"engine":134.15,"service":296.94}}}"#,
        )
        .unwrap();
        let s = QueryStats::from_json(&v).unwrap();
        assert_eq!(s.server, Some(Duration::from_nanos(14_085_800)));
        assert_eq!(s.queue, Some(Duration::from_micros(12_500)));
        assert_eq!(s.cpu, Some(Duration::from_nanos(109_375_000)));
        assert_eq!((s.rows_scanned, s.hot_hit, s.hot_miss, s.cold_hit, s.cold_miss), (Some(377_208), Some(373_952), Some(0), Some(0), Some(0)));
    }

    /// What is missing is none; numbers may come as text; an answer without statistics has none.
    #[test]
    fn statistics_are_read_leniently() {
        let v: Value = serde_json::from_str(r#"{"query":{"executionTime":"0.5","inputDatasetStatistics":{"rows":{"scanned":"12"}}}}"#).unwrap();
        let s = QueryStats::from_json(&v).unwrap();
        assert_eq!((s.server, s.rows_scanned, s.cpu, s.queue), (Some(Duration::from_millis(500)), Some(12), None, None));
        assert_eq!(QueryStats::from_json(&Value::Null), None);
        assert_eq!(QueryStats::from_json(&serde_json::json!({"query": {"executionTime": "soon"}})), None);
    }

    #[test]
    fn timespans_in_their_c_form() {
        assert_eq!(timespan("00:00:00"), Some(Duration::ZERO));
        assert_eq!(timespan("01:02:03.5"), Some(Duration::from_millis(3_723_500)));
        assert_eq!(timespan("1.02:00:03.0040005"), Some(Duration::new(93_603, 4_000_500)));
        for bad in ["-01:30:00", "1:2", "00:60:00", "x", "00:00:00.", "00:00:00.12345678901"] {
            assert_eq!(timespan(bad), None, "{bad}");
        }
    }

    /// A timespan too large for a duration is none, never an overflow: a server's answer must
    /// not end the app (release builds abort on a panic).
    #[test]
    fn a_huge_timespan_is_none() {
        for huge in ["213503982334601.23:59:59", "9999999999999999999:00:00", "5124095576030432:00:00", "18446744073709551615.00:00:00"] {
            assert_eq!(timespan(huge), None, "{huge}");
            let v: Value = serde_json::from_str(&format!(r#"{{"query":{{"executionTime":1,"resourceUsage":{{"cpu":{{"totalCpu":"{huge}"}}}}}}}}"#)).unwrap();
            assert_eq!(QueryStats::from_json(&v).map(|s| s.cpu), Some(None), "{huge}");
        }
        assert_eq!(timespan("10675199.02:48:05"), Some(Duration::from_secs(922_337_203_685)), "large, but a duration");
    }
}
