//! Interval texts as PostgreSQL 17 writes them, sorted by [`Collate::Interval`] as the server
//! sorts the intervals they stand for, in each `IntervalStyle` it writes: `postgres` (its
//! default), `postgres_verbose`, `sql_standard` and `iso_8601`. The grid and Local sort an
//! interval column by that collation, and a pin keeps the text in whichever style the server had.
//!
//! Needs Docker, so it is ignored: `cargo test -p kvero-core --test pg_intervals -- --ignored`.
//! The container is named `kvero-test-pg-intervals-…`, publishes no port (psql runs inside it,
//! over its socket, without a password) and is removed at the end (`kvero_testkit::Container`).

use std::cmp::Ordering;
use std::time::{Duration, Instant};

use kvero_core::collate::Collate;
use kvero_testkit::{Container, PG_IMAGE, docker_output};

/// Intervals as the server reads them: every part alone and with the others, both signs and
/// mixed ones, fractions, the longest and shortest, the infinities, and lengths that are equal
/// although written apart (`1 mon` and `30 days`).
const SAMPLES: &[&str] = &[
    "0",
    "1 year 2 mons 3 days 04:05:06",
    "-1 year -2 mons +3 days -04:05:06",
    "1 year -2 mons",
    "-1 year 2 mons",
    "3 days -04:05:06",
    "-3 days 04:05:06",
    "1 year 2 mons",
    "3 days",
    "04:05:06",
    "-04:05:06",
    "1.5 seconds",
    "-1.5 seconds",
    "0.000001 seconds",
    "-0.000001 seconds",
    "1 mon",
    "30 days",
    "720 hours",
    "1 day",
    "24 hours",
    "-1 day",
    "-24 hours",
    "1 year",
    "12 mons",
    "360 days",
    "-1 year",
    "100 years",
    "-100 years",
    "3000000 hours",
    "125000 days",
    "1 mon -1 day",
    "-1 mon 1 day",
    "1 day -1 second",
    "-1 day 1 second",
    "1 mon 00:00:00.000001",
    "-1 mon -00:00:00.000001",
    "1.5 months",
    "-1.5 years",
    "-0.5 days",
    "1 week",
    "1 decade",
    "2 hours 30 minutes",
    "-2 hours -30 minutes 1.25 seconds",
    "1 day 2 hours -3 minutes",
    "178956970 years 7 mons 2147483647 days 2562047788:00:54.775806",
    "-178956970 years -8 mons -2147483648 days -2562047788:00:54.775807",
    // The time part's ends: PostgreSQL 17 refuses -2562047788:00:54.775808.
    "2562047788:00:54.775807",
    "-2562047788:00:54.775807",
    "2147483647 days",
    "-2147483648 days",
    "infinity",
    "-infinity",
];

const STYLES: &[&str] = &["postgres", "postgres_verbose", "sql_standard", "iso_8601"];

/// A PostgreSQL 17 server in a container of its own, removed when dropped.
struct Server {
    container: Container,
}

impl Server {
    fn start() -> Server {
        let name = format!("kvero-test-pg-intervals-{}", std::process::id());
        // Only psql inside the container connects, over its socket: no password is needed.
        let container = Container::run(name, &["--rm", "-e", "POSTGRES_HOST_AUTH_METHOD=trust"], PG_IMAGE, &[]);
        let server = Server { container };
        let deadline = Instant::now() + Duration::from_secs(120);
        // The entrypoint runs a server for its set-up first; the real one listens on TCP.
        while !docker_output(&["exec", server.container.name(), "pg_isready", "-q", "-h", "127.0.0.1", "-U", "postgres"]).status.success() {
            assert!(Instant::now() < deadline, "PostgreSQL did not come up:\n{}", server.container.logs());
            std::thread::sleep(Duration::from_millis(500));
        }
        server
    }

    /// The rows `sql` gives, as psql writes them unaligned: fields between `|`.
    fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        let out = docker_output(&["exec", self.container.name(), "psql", "-X", "-q", "-At", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-c", sql]);
        assert!(out.status.success(), "{sql}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().lines().map(|l| l.split('|').map(str::to_string).collect()).collect()
    }
}

/// Each style's texts of [`SAMPLES`] in the server's order, with the rank of their length (equal
/// lengths share one): Collate::Interval reads every one of them and orders any two as their ranks.
#[test]
#[ignore = "needs Docker; see the file header"]
fn intervals_sort_by_their_length_in_every_style() {
    let pg = Server::start();
    let values: Vec<String> = SAMPLES.iter().enumerate().map(|(i, s)| format!("({i}, '{s}')")).collect();
    pg.rows(&format!("CREATE TABLE samples (n int, iv interval); INSERT INTO samples VALUES {}", values.join(", ")));
    let mut wrong = Vec::new();
    for style in STYLES {
        let rows = pg.rows(&format!("SET IntervalStyle = {style}; SELECT dense_rank() OVER (ORDER BY iv), iv::text AS text FROM samples ORDER BY iv, n"));
        assert_eq!(rows.len(), SAMPLES.len(), "{style}");
        let texts: Vec<(u32, &str)> = rows.iter().map(|r| (r[0].parse().unwrap(), r[1].as_str())).collect();
        eprintln!("{style}:");
        for (rank, text) in &texts {
            eprintln!("  {rank:3} {text}");
        }
        // `!` is no interval and sorts before every text as bytes, so after a text that is one.
        for (_, text) in &texts {
            if Collate::Interval.compare(text, "!") != Ordering::Less {
                wrong.push(format!("{style}: {text:?} is not read"));
            }
        }
        for (ra, a) in &texts {
            for (rb, b) in &texts {
                let got = Collate::Interval.compare(a, b);
                if got != ra.cmp(rb) {
                    wrong.push(format!("{style}: {a:?} against {b:?} is {got:?}, the server has {:?}", ra.cmp(rb)));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
