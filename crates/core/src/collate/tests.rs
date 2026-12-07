use super::*;
use crate::driver::Forms;

fn sorted(c: Collate, values: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = values.iter().map(|s| s.to_string()).collect();
    v.sort_by(|a, b| c.compare(a, b));
    v
}

#[test]
fn names() {
    let names: Vec<String> = Collate::all().into_iter().map(Collate::name).collect();
    assert_eq!(
        names,
        [
            "decimal", "date", "timestamp", "timestamptz", "time", "interval", "ci", "ai", "ci_ai", "pad", "ci_pad", "ai_pad", "ci_ai_pad", "ci_ascii",
            "ci_ascii_pad", "ci_lower", "ci_lower_ai", "ci_lower_pad", "ci_lower_ai_pad", "ci_forms", "ci_forms_ai", "ci_forms_pad", "ci_forms_ai_pad",
            "ci_uca", "ai_uca", "ci_ai_uca", "ci_pad_uca", "ai_pad_uca", "ci_ai_pad_uca", "ci_forms_uca", "ci_forms_ai_uca", "ci_forms_pad_uca",
            "ci_forms_ai_pad_uca", "ci_uca400", "ai_uca400", "ci_ai_uca400", "ci_pad_uca400", "ai_pad_uca400", "ci_ai_pad_uca400", "ci_forms_uca400",
            "ci_forms_ai_uca400", "ci_forms_pad_uca400", "ci_forms_ai_pad_uca400", "ci_uca520", "ai_uca520", "ci_ai_uca520", "ci_pad_uca520", "ai_pad_uca520",
            "ci_ai_pad_uca520", "ci_forms_uca520", "ci_forms_ai_uca520", "ci_forms_pad_uca520", "ci_forms_ai_pad_uca520", "ci_win", "ai_win", "ci_ai_win",
            "ci_pad_win", "ai_pad_win", "ci_ai_pad_win", "ci_forms_win", "ci_forms_ai_win", "ci_forms_pad_win", "ci_forms_ai_pad_win", "ci_gen", "ai_gen",
            "ci_ai_gen", "ci_pad_gen", "ai_pad_gen", "ci_ai_pad_gen", "ci_forms_gen", "ci_forms_ai_gen", "ci_forms_pad_gen", "ci_forms_ai_pad_gen"
        ]
    );
    // A letter's forms go with `case` alone, and not with SQLite's rule.
    let forms = TextRules { forms: Forms::Compatible, ..TextRules::EXACT };
    assert_eq!(Collate::of(ColumnKind::Text, forms), None);
    assert_eq!(Collate::of(ColumnKind::Text, TextRules { ascii: true, case: true, ..forms }).map(Collate::name).as_deref(), Some("ci_ascii"));
    // SQLite's ASCII case rule goes with `case` alone, and replaces the accent rule.
    let ascii = TextRules { ascii: true, ..TextRules::EXACT };
    assert_eq!(Collate::of(ColumnKind::Text, ascii), None);
    assert_eq!(Collate::of(ColumnKind::Text, TextRules { case: true, accents: true, ..ascii }).map(Collate::name).as_deref(), Some("ci_ascii"));
    // The letters' order goes with case or accents, and not with SQLite's rule or `citext`'s.
    let windows = TextRules { trailing_spaces: true, alphabet: crate::driver::Alphabet::Windows, ..TextRules::EXACT };
    assert_eq!(Collate::of(ColumnKind::Text, windows).map(Collate::name).as_deref(), Some("pad"));
    assert_eq!(Collate::of(ColumnKind::Text, TextRules { case: true, ..windows }).map(Collate::name).as_deref(), Some("ci_pad_win"));
    assert_eq!(Collate::of(ColumnKind::Text, TextRules { case: true, ascii: true, ..windows }).map(Collate::name).as_deref(), Some("ci_ascii_pad"));
    assert_eq!(Collate::of(ColumnKind::Text, TextRules { case: true, forms: Forms::Lower, ..windows }).map(Collate::name).as_deref(), Some("ci_lower_pad"));
}

/// Every text rule's collation reads back from its name, and so does an enum's and a set's that
/// matches under it: SQLite finds a pinned column's collation by name ([`Order::from_name`]).
#[test]
fn every_text_rule_reads_back_from_its_name() {
    let alphabets = [Alphabet::CodePoint, Alphabet::Unicode, Alphabet::Unicode400, Alphabet::Unicode520, Alphabet::Windows, Alphabet::General];
    for alphabet in alphabets {
        for forms in [Forms::Lower, Forms::Final, Forms::Compatible] {
            for bits in 0..16u8 {
                let [case, accents, trailing_spaces, ascii] = [1, 2, 4, 8].map(|b| bits & b != 0);
                let rules = TextRules { case, accents, trailing_spaces, ascii, forms, alphabet };
                let Some(collate) = Collate::of(ColumnKind::Text, rules) else { continue };
                assert_eq!(Order::from_name(&collate.name()), Some(Order::Collate(collate)), "{rules:?}");
                let plain = plain(rules);
                for order in [Order::enumeration(vec!["a".into(), "B".into()], plain), Order::set(vec!["a".into()], plain)] {
                    assert_eq!(Order::from_name(&order.name()).as_ref(), Some(&order), "{rules:?}");
                }
            }
        }
    }
}

#[test]
fn timestamps_by_their_time_whatever_the_spelling() {
    let c = Collate::Timestamp;
    assert_eq!(c.compare("2024-02-29 13:45:01.000", "2024-02-29 13:45:01"), Ordering::Equal);
    assert_eq!(c.compare("2024-02-29 13:45:01.0000000", "2024-02-29T13:45:01"), Ordering::Equal);
    assert_eq!(c.compare("2024-02-29", "2024-02-29 00:00:00"), Ordering::Equal);
    assert_eq!(c.compare("2024-02-29 09:00", "2024-02-29 09:00:00.000"), Ordering::Equal);
    // An offset is ignored for a timestamp without a time zone.
    assert_eq!(c.compare("2024-02-29 12:00:00+02", "2024-02-29 12:00:00"), Ordering::Equal);
    assert_eq!(
        sorted(c, &["2024-02-29 13:45:01.123", "infinity", "2024-02-29 09:00:00", "-infinity", "nonsense", "0044-03-15 BC", "9999-12-31 23:59:59"]),
        ["-infinity", "0044-03-15 BC", "2024-02-29 09:00:00", "2024-02-29 13:45:01.123", "9999-12-31 23:59:59", "infinity", "nonsense"]
    );
    assert_eq!(c.compare("2024-02-28 23:59:59.999999999", "2024-02-29"), Ordering::Less);
    assert_eq!(c.compare("1999-12-31", "2000-01-01"), Ordering::Less);
}

#[test]
fn instants_dates_and_times() {
    let c = Collate::Instant;
    assert_eq!(c.compare("2024-02-29 12:00:00 +02:00", "2024-02-29 10:00:00 +00:00"), Ordering::Equal);
    assert_eq!(c.compare("2024-02-29 12:00:00+02", "2024-02-29 11:00:00+00"), Ordering::Less);
    assert_eq!(c.compare("2024-02-29 10:00:00.0000000 +00:00", "2024-02-29 10:00:00Z"), Ordering::Equal);
    // Without an offset, UTC.
    assert_eq!(c.compare("2024-02-29", "2024-02-29 00:00:00+00"), Ordering::Equal);
    assert_eq!(c.compare("2024-02-29 01:00:00-0130", "2024-02-29 02:30:00Z"), Ordering::Equal);

    let d = Collate::Date;
    assert_eq!(d.compare("2024-02-29", "2024-02-29 13:00"), Ordering::Equal);
    assert_eq!(sorted(d, &["2024-02-29", "0001-01-01", "9999-12-31", "2024-01-01"]), ["0001-01-01", "2024-01-01", "2024-02-29", "9999-12-31"]);
    // A day the month does not have is no date, not the day it would run over into.
    for c in [Collate::Date, Collate::Timestamp, Collate::Instant] {
        assert_ne!(c.compare("2024-02-31", "2024-03-02"), Ordering::Equal, "{c:?}");
        assert_ne!(c.compare("2023-02-29 10:00", "2023-03-01 10:00"), Ordering::Equal, "{c:?}");
        assert_eq!(c.compare("0001-02-29 BC", "0001-02-29 BC"), Ordering::Equal, "1 BC is a leap year");
    }
    assert_eq!(sorted(d, &["2024-02-31", "2024-03-02", "2024-02-29"]), ["2024-02-29", "2024-03-02", "2024-02-31"]);

    let t = Collate::Time;
    assert_eq!(t.compare("13:45:01.123", "13:45:01.1230000"), Ordering::Equal);
    assert_eq!(t.compare("09:00", "09:00:00.000"), Ordering::Equal);
    // MySQL's TIME is a duration.
    assert_eq!(sorted(t, &["13:45:01", "100:00:00", "-01:00:00", "09:00:00"]), ["-01:00:00", "09:00:00", "13:45:01", "100:00:00"]);
    // PostgreSQL's timetz: at UTC, then eastern offsets first.
    assert_eq!(sorted(t, &["11:00:00+00", "12:00:00+02", "10:00:00+00", "09:30:00-01"]), ["12:00:00+02", "10:00:00+00", "09:30:00-01", "11:00:00+00"]);
    assert_ne!(t.compare("12:00:00+02", "10:00:00+00"), Ordering::Equal);
}

/// Any year of the up to 18 digits a date is read with is a value, in its place (B101: one of
/// 18 digits overflowed the count of days, a panic in a debug build and a wrong key in a
/// release one); a year of 19 is no date and sorts after every one, by every collation of dates
/// and times.
#[test]
fn dates_with_the_longest_years() {
    let max = "999999999999999999";
    for c in [Collate::Date, Collate::Timestamp, Collate::Instant] {
        assert_eq!(
            sorted(
                c,
                &[
                    "2024-01-01",
                    &format!("{max}-12-31 23:59:59.999999999-15:59:59"),
                    &format!("{max}-01-01 BC"),
                    "infinity",
                    &format!("1{max}-01-01"),
                    &format!("{max}-01-01"),
                    &format!("{max}-01-01 00:00:00 BC"),
                    "-infinity",
                ]
            ),
            [
                "-infinity".to_string(),
                format!("{max}-01-01 BC"),
                format!("{max}-01-01 00:00:00 BC"),
                "2024-01-01".into(),
                format!("{max}-01-01"),
                format!("{max}-12-31 23:59:59.999999999-15:59:59"),
                "infinity".into(),
                format!("1{max}-01-01"),
            ],
            "{}",
            c.name()
        );
        assert_eq!(c.compare(&format!("{max}-01-01"), "2024-01-01"), Ordering::Greater, "{}", c.name());
        assert_eq!(c.compare(&format!("{max}-01-01"), &format!("{max}-01-01")), Ordering::Equal);
    }
}

#[test]
fn intervals_by_their_length() {
    let c = Collate::Interval;
    assert_eq!(c.compare("1 mon", "30 days"), Ordering::Equal);
    assert_eq!(c.compare("1 day", "24:00:00"), Ordering::Equal);
    assert_eq!(c.compare("1 year", "12 mons"), Ordering::Equal);
    assert_eq!(c.compare("-1 days +02:00:00", "-22:00:00"), Ordering::Equal);
    assert_eq!(c.compare("@ 1 day ago", "-1 days"), Ordering::Equal);
    assert_eq!(
        sorted(c, &["10 days", "2 days", "1 day", "01:00:00", "-00:30:00", "00:00:00", "1 day 00:00:01.5", "1 year"]),
        ["-00:30:00", "00:00:00", "01:00:00", "1 day", "1 day 00:00:01.5", "2 days", "10 days", "1 year"]
    );
}

/// PostgreSQL keeps an interval's time apart from its days and writes it as hours, up to
/// 2562047788 of them. Any such count compares as a length, exactly, and without overflowing
/// (B75); a time of day still has at most 24 hours.
#[test]
fn intervals_with_many_hours() {
    let c = Collate::Interval;
    assert_eq!(c.compare("3000000:00:00", "125000 days"), Ordering::Equal);
    assert_eq!(c.compare("2562047:59:59", "0 days"), Ordering::Greater);
    assert_eq!(c.compare("-2562047:59:59", "0 days"), Ordering::Less);
    assert_eq!(c.compare("2562047:59:59", "106751 days 23:59:59"), Ordering::Equal);
    // PostgreSQL's longest and shortest time parts, alone and after its longest days and
    // months.
    assert_eq!(c.compare("2562047788:00:54.775807", "106751991 days 04:00:54.775807"), Ordering::Equal);
    assert_eq!(c.compare("-2562047788:00:54.775808", "-106751991 days -04:00:54.775808"), Ordering::Equal);
    assert_eq!(c.compare("2562047788:00:54.775807", "2562047788:00:54.775806"), Ordering::Greater);
    assert_eq!(
        sorted(
            c,
            &[
                "178956970 years 7 mons 2147483647 days 2562047788:00:54.775807",
                "2562047788:00:54.775807",
                "-178956970 years -8 mons -2147483648 days -2562047788:00:54.775808",
                "00:00:00",
                "-2562047788:00:54.775808",
            ]
        ),
        [
            "-178956970 years -8 mons -2147483648 days -2562047788:00:54.775808",
            "-2562047788:00:54.775808",
            "00:00:00",
            "2562047788:00:54.775807",
            "178956970 years 7 mons 2147483647 days 2562047788:00:54.775807",
        ]
    );
    // Not values, and no overflow: counts no interval has, and a timestamp's or a time's
    // clock beyond what those types allow.
    for text in ["inf days inf days", "1e300 years 1e300 years", "NaN days", "@ 1e38 secs 1e38 secs ago"] {
        assert_eq!(c.compare(text, "0 days"), Ordering::Greater, "{text}");
    }
    assert_eq!(Collate::Timestamp.compare("2024-02-29 3000000:00:00", "2024-02-29"), Ordering::Greater);
    assert_eq!(Collate::Time.compare("3000000:00:00", "00:00:00"), Ordering::Greater);
}

/// Intervals as PostgreSQL 17 writes each of them under `SET IntervalStyle` to `postgres`,
/// `postgres_verbose`, `sql_standard` and `iso_8601`, copied from the server
/// (`tests/pg_intervals.rs` prints them), with the rank of their length as the server sorts
/// them: shorter first, equal lengths with equal ranks.
const STYLES: &[(u32, [&str; 4])] = &[
    (1, ["-infinity", "-infinity", "-infinity", "-infinity"]),
    (
        2,
        [
            "-178956970 years -8 mons -2147483648 days -2562047788:00:54.775807",
            "@ 178956970 years 8 mons 2147483648 days 2562047788 hours 54.775807 secs ago",
            "-178956970-8 -2147483648 -2562047788:00:54.775807",
            "P-178956970Y-8M-2147483648DT-2562047788H-54.775807S",
        ],
    ),
    (3, ["-2147483648 days", "@ 2147483648 days ago", "-2147483648 0:00:00", "P-2147483648D"]),
    (4, ["-2562047788:00:54.775807", "@ 2562047788 hours 54.775807 secs ago", "-2562047788:00:54.775807", "PT-2562047788H-54.775807S"]),
    (5, ["-100 years", "@ 100 years ago", "-100-0", "P-100Y"]),
    (6, ["-1 years -6 mons", "@ 1 year 6 mons ago", "-1-6", "P-1Y-6M"]),
    (7, ["-1 years -2 mons +3 days -04:05:06", "@ 1 year 2 mons -3 days 4 hours 5 mins 6 secs ago", "-1-2 +3 -4:05:06", "P-1Y-2M3DT-4H-5M-6S"]),
    (8, ["-1 years", "@ 1 year ago", "-1-0", "P-1Y"]),
    (9, ["-10 mons", "@ 10 mons ago", "-0-10", "P-10M"]),
    (10, ["-1 mons -00:00:00.000001", "@ 1 mon 0.000001 secs ago", "-0-1 +0 -0:00:00.000001", "P-1MT-0.000001S"]),
    (11, ["-1 mons +1 day", "@ 1 mon -1 days ago", "-0-1 +1 +0:00:00", "P-1M1D"]),
    (12, ["-3 days +04:05:06", "@ 3 days -4 hours -5 mins -6 secs ago", "+0-0 -3 +4:05:06", "P-3DT4H5M6S"]),
    (13, ["-1 days", "@ 1 day ago", "-1 0:00:00", "P-1D"]),
    (13, ["-24:00:00", "@ 24 hours ago", "-24:00:00", "PT-24H"]),
    (14, ["-1 days +00:00:01", "@ 1 day -1 sec ago", "+0-0 -1 +0:00:01", "P-1DT1S"]),
    (16, ["-04:05:06", "@ 4 hours 5 mins 6 secs ago", "-4:05:06", "PT-4H-5M-6S"]),
    (17, ["-02:29:58.75", "@ 2 hours 29 mins 58.75 secs ago", "-2:29:58.75", "PT-2H-29M-58.75S"]),
    (18, ["-00:00:01.5", "@ 1.5 secs ago", "-0:00:01.5", "PT-1.5S"]),
    (19, ["-00:00:00.000001", "@ 0.000001 secs ago", "-0:00:00.000001", "PT-0.000001S"]),
    (20, ["00:00:00", "@ 0", "0", "PT0S"]),
    (21, ["00:00:00.000001", "@ 0.000001 secs", "0:00:00.000001", "PT0.000001S"]),
    (22, ["00:00:01.5", "@ 1.5 secs", "0:00:01.5", "PT1.5S"]),
    (24, ["04:05:06", "@ 4 hours 5 mins 6 secs", "4:05:06", "PT4H5M6S"]),
    (25, ["1 day -00:00:01", "@ 1 day -1 sec", "+0-0 +1 -0:00:01", "P1DT-1S"]),
    (26, ["1 day", "@ 1 day", "1 0:00:00", "P1D"]),
    (26, ["24:00:00", "@ 24 hours", "24:00:00", "PT24H"]),
    (27, ["1 day 01:57:00", "@ 1 day 1 hour 57 mins", "1 1:57:00", "P1DT1H57M"]),
    (28, ["3 days -04:05:06", "@ 3 days -4 hours -5 mins -6 secs", "+0-0 +3 -4:05:06", "P3DT-4H-5M-6S"]),
    (31, ["1 mon -1 days", "@ 1 mon -1 days", "+0-1 -1 +0:00:00", "P1M-1D"]),
    (32, ["1 mon", "@ 1 mon", "0-1", "P1M"]),
    (32, ["30 days", "@ 30 days", "30 0:00:00", "P30D"]),
    (32, ["720:00:00", "@ 720 hours", "720:00:00", "PT720H"]),
    (33, ["1 mon 00:00:00.000001", "@ 1 mon 0.000001 secs", "+0-1 +0 +0:00:00.000001", "P1MT0.000001S"]),
    (34, ["1 mon 15 days", "@ 1 mon 15 days", "+0-1 +15 +0:00:00", "P1M15D"]),
    (35, ["10 mons", "@ 10 mons", "0-10", "P10M"]),
    (36, ["1 year", "@ 1 year", "1-0", "P1Y"]),
    (36, ["360 days", "@ 360 days", "360 0:00:00", "P360D"]),
    (37, ["1 year 2 mons", "@ 1 year 2 mons", "1-2", "P1Y2M"]),
    (38, ["1 year 2 mons 3 days 04:05:06", "@ 1 year 2 mons 3 days 4 hours 5 mins 6 secs", "+1-2 +3 +4:05:06", "P1Y2M3DT4H5M6S"]),
    (41, ["3000000:00:00", "@ 3000000 hours", "3000000:00:00", "PT3000000H"]),
    (41, ["125000 days", "@ 125000 days", "125000 0:00:00", "P125000D"]),
    (42, ["2562047788:00:54.775807", "@ 2562047788 hours 54.775807 secs", "2562047788:00:54.775807", "PT2562047788H54.775807S"]),
    (43, ["2147483647 days", "@ 2147483647 days", "2147483647 0:00:00", "P2147483647D"]),
    (
        44,
        [
            "178956970 years 7 mons 2147483647 days 2562047788:00:54.775806",
            "@ 178956970 years 7 mons 2147483647 days 2562047788 hours 54.775806 secs",
            "+178956970-7 +2147483647 +2562047788:00:54.775806",
            "P178956970Y7M2147483647DT2562047788H54.775806S",
        ],
    ),
    (45, ["infinity", "infinity", "infinity", "infinity"]),
];

/// Every interval sorts by its length whichever style the server writes it in, the infinities
/// before and after every length (B75: they sorted as text after every value, and `sql_standard`
/// and ISO 8601 texts were not read at all).
#[test]
fn intervals_in_every_style_postgresql_writes() {
    let c = Collate::Interval;
    let texts: Vec<(u32, &str)> = STYLES.iter().flat_map(|(rank, texts)| texts.iter().map(move |t| (*rank, *t))).collect();
    for &(ra, a) in &texts {
        // `!` is no interval and sorts before every text as bytes, so after a text that is one.
        assert_eq!(c.compare(a, "!"), Ordering::Less, "{a} is read");
        for &(rb, b) in &texts {
            assert_eq!(c.compare(a, b), ra.cmp(&rb), "{a} against {b}");
        }
    }
    // A sign before the first part alone is the whole value's; with mixed signs each part has
    // its own.
    assert_eq!(c.compare("-1 2:00:00", "-26:00:00"), Ordering::Equal);
    assert_eq!(c.compare("-1-2", "-14 mons"), Ordering::Equal);
    assert_eq!(c.compare("+1-2 -3 +4:05:06", "1 year 2 mons -3 days +04:05:06"), Ordering::Equal);
    assert_eq!(c.compare("-0-1 +1 -0:00:00.5", "-1 mons +1 day -00:00:00.5"), Ordering::Equal);
    // Not intervals in any style, and no panic on what is cut short or out of order.
    for text in [
        "", "P", "PT", "P1DT", "P1D1Y", "PT1H1H", "PT1S1M", "P1.5.5S", "P1", "PTS", "Pizza", "1-", "-", "+", "1 2", "1-2-3", "1.5-2", "1-123", "4:05:06 1",
        "1 2 3:00:00", "1-2 1-2", "4:05:06 1-2", "--1-2", "é-1", "-é", "@", "@ ago", "1 day 0", "+infinity days",
    ] {
        assert_eq!(c.compare(text, "0"), Ordering::Greater, "{text:?}");
    }
}

/// KQL sends a `datetime` with its fraction trimmed (`…:59.5Z`, `…:59Z`, up to seven digits):
/// a column of them sorts by instant, whatever the number of digits, as text would not
/// (`.` sorts before `Z`), in the grid's sort as in a pin's collation.
#[test]
fn kql_datetimes_by_their_instant_whatever_the_fraction() {
    let c = Collate::Instant;
    assert_eq!(c.compare("2017-08-24T06:59:59.5Z", "2017-08-24T06:59:59Z"), Ordering::Greater);
    assert_eq!(c.compare("2018-02-01T17:33:09.788Z", "2018-02-01T17:33:09.7880000Z"), Ordering::Equal);
    let texts = [
        "2017-08-24T06:59:59.5Z", "2017-08-24T07:00:00Z", "2017-08-24T06:59:59Z", "2017-08-24T06:59:59.0000001Z", "0001-01-01T00:00:00Z",
        "2017-08-24T06:59:59.4999999Z",
    ];
    let want = [
        "0001-01-01T00:00:00Z", "2017-08-24T06:59:59Z", "2017-08-24T06:59:59.0000001Z", "2017-08-24T06:59:59.4999999Z", "2017-08-24T06:59:59.5Z",
        "2017-08-24T07:00:00Z",
    ];
    assert_eq!(sorted(c, &texts), want);
    let mut grid = texts.to_vec();
    grid.sort_by(|a, b| crate::result::view::compare_cells(ColumnKind::TimestampTz, Cell::Text(a), Cell::Text(b)));
    assert_eq!(grid, want);
}

/// A KQL `timespan` comes in .NET's `c` form, `[-][d.]hh:mm:ss[.fffffff]`: with and without days,
/// signed, with up to seven fraction digits, it sorts by its length among PostgreSQL's forms, and
/// a column that mixes them does not come out mixed.
#[test]
fn timespans_in_the_dotnet_form() {
    let c = Collate::Interval;
    assert_eq!(c.compare("1.02:00:03.0040005", "1 day 02:00:03.0040005"), Ordering::Equal);
    assert_eq!(c.compare("1.00:00:00", "24:00:00"), Ordering::Equal);
    assert_eq!(c.compare("-1.02:00:00", "-26:00:00"), Ordering::Equal);
    assert_eq!(c.compare("00:00:00.0000001", "00:00:00"), Ordering::Greater);
    assert_eq!(c.compare("00:00:00.0000001", "00:00:00.0000002"), Ordering::Less);
    // TimeSpan's own limits.
    assert_eq!(c.compare("10675199.02:48:05.4775807", "10675199 days 02:48:05.4775807"), Ordering::Equal);
    assert_eq!(c.compare("-10675199.02:48:05.4775808", "-10675199 days -02:48:05.4775808"), Ordering::Equal);
    assert_eq!(
        sorted(c, &["1.02:00:03.0040005", "01:00:00", "-01:30:00", "10.00:00:00", "2.00:00:00", "23:59:59.9999999", "-1.00:00:00", "00:00:00", "nonsense"]),
        ["-1.00:00:00", "-01:30:00", "00:00:00", "01:00:00", "23:59:59.9999999", "1.02:00:03.0040005", "2.00:00:00", "10.00:00:00", "nonsense"]
    );
    // A day part needs a clock after it, with hours below 24, and digits before its point.
    for text in ["1.", "1.02", "1.24:00:00", ".02:00:00", "1.5.02:00:00", "1..02:00:00", "-.02:00:00", "x.02:00:00"] {
        assert_eq!(c.compare(text, "00:00:00"), Ordering::Greater, "{text:?}");
    }
    // A timestamp's or a time's clock still has no day part.
    assert_eq!(Collate::Timestamp.compare("2024-02-29 1.02:00:00", "2024-02-29"), Ordering::Greater);
    assert_eq!(Collate::Time.compare("1.02:00:00", "00:00:00"), Ordering::Greater);
}

#[test]
fn text_by_what_its_server_ignores() {
    let ci_ai = Collate::Text(TextRules { case: true, accents: true, trailing_spaces: false, ..TextRules::EXACT });
    assert_eq!(ci_ai.compare("a", "Ä"), Ordering::Equal);
    assert_eq!(ci_ai.compare("Straße", "STRASSE"), Ordering::Equal);
    assert_eq!(ci_ai.compare("b ", "b"), Ordering::Greater);
    assert_eq!(sorted(ci_ai, &["b", "Ä", "B", "a", "é", "Zürich", "zebra"]), ["Ä", "a", "b", "B", "é", "zebra", "Zürich"]);

    let ci_pad = Collate::Text(TextRules { case: true, accents: false, trailing_spaces: true, ..TextRules::EXACT });
    assert_eq!(ci_pad.compare("B ", "b"), Ordering::Equal);
    assert_eq!(ci_pad.compare("a", "ä"), Ordering::Less);
    // Accents order after their letter, not after `z`.
    assert_eq!(sorted(ci_pad, &["b", "ä", "a", "z"]), ["a", "ä", "b", "z"]);
    // Only accent-insensitive collations read ß as ss (PostgreSQL's citext does not).
    assert_ne!(ci_pad.compare("Straße", "STRASSE"), Ordering::Equal);

    let pad = Collate::Text(TextRules { case: false, accents: false, trailing_spaces: true, ..TextRules::EXACT });
    assert_eq!(pad.compare("b  ", "b"), Ordering::Equal);
    assert_eq!(pad.compare("A", "a"), Ordering::Less);

    let ai = Collate::Text(TextRules { case: false, accents: true, trailing_spaces: false, ..TextRules::EXACT });
    assert_eq!(ai.compare("é", "e"), Ordering::Equal);
    assert_eq!(ai.compare("É", "e"), Ordering::Greater, "case still counts, lower first");
    for c in 'ā'..='ž' {
        assert!(base_letter(c).is_ascii() || base_letter(c) == c, "{c}");
    }
    assert_eq!(base_letter('Ž'), 'Z');
    assert_eq!(base_letter('ł'), 'l');
    assert_eq!(base_letter('Œ'), 'Œ');
}

/// Accent-insensitive rules drop the accents of every script through Unicode's decomposition:
/// Greek's tonos and dialytika, the Cyrillic diaeresis, Vietnamese's stacked marks, and marks
/// written as characters of their own. `й` stays a letter, as MySQL and SQL Server read it.
#[test]
fn accents_beyond_latin() {
    let ci_ai = Collate::Text(TextRules { case: true, accents: true, ..TextRules::EXACT });
    for (a, b) in [
        ("ά", "α"),
        ("ΐ", "ι"),
        ("Ϊ", "ι"),
        ("ἄ", "α"),
        ("ё", "е"),
        ("Ёлка", "елка"),
        ("ї", "і"),
        ("ệ", "e"),
        ("Tiếng Việt", "tieng viet"),
        ("đ", "d"),
        ("ǎ", "a"),
        ("e\u{301}", "é"),
    ] {
        assert_eq!(ci_ai.compare(a, b), Ordering::Equal, "{a} = {b}");
    }
    assert_eq!(ci_ai.compare("й", "и"), Ordering::Greater);
    assert_eq!(ci_ai.compare("Й", "й"), Ordering::Equal);
    // Both servers keep `ŧ` apart from `t`, too, and sort it after it (`alphabet`'s tests).
    assert_ne!(ci_ai.compare("ŧ", "t"), Ordering::Equal);
    // `ǿ` is `ø` with an accent, and so `o`; Arabic's letters with hamza are letters of their own.
    assert_eq!(ci_ai.compare("ǿ", "o"), Ordering::Equal);
    assert_ne!(ci_ai.compare("ئ", "ي"), Ordering::Equal);
    assert_eq!(ci_ai.compare("한국", "한국"), Ordering::Equal);
    assert_ne!(ci_ai.compare("한", "하"), Ordering::Equal);
    // Marks of other scripts are no accents: Hindi's vowel signs are letters.
    assert_ne!(ci_ai.compare("कि", "क"), Ordering::Equal);
    assert_eq!(sorted(ci_ai, &["κ", "Α", "β", "ά"]), ["Α", "ά", "β", "κ"].map(String::from));
    assert_eq!(sorted(ci_ai, &["к", "й", "ё", "и", "е"]), ["ё", "е", "и", "й", "к"].map(String::from));

    // Accents that count still order after their letter, and case after them.
    let ci = Collate::Text(TextRules { case: true, ..TextRules::EXACT });
    assert_eq!(ci.compare("ά", "Ά"), Ordering::Equal);
    assert_eq!(sorted(ci, &["β", "ά", "α"]), ["α", "ά", "β"].map(String::from));
    let ai = Collate::Text(TextRules { accents: true, ..TextRules::EXACT });
    assert_eq!(ai.compare("ά", "α"), Ordering::Equal);
    assert_eq!(ai.compare("Ά", "α"), Ordering::Greater);
}

/// SQLite's `NOCASE`: the case of ASCII letters alone, the rest byte for byte, no levels.
#[test]
fn sqlite_nocase() {
    let nocase = Collate::Text(TextRules { case: true, ascii: true, ..TextRules::EXACT });
    assert_eq!(nocase.compare("ABC", "abc"), Ordering::Equal);
    assert_eq!(nocase.compare("Ä", "ä"), Ordering::Less);
    assert_eq!(nocase.compare("ä", "z"), Ordering::Greater);
    // `_` sorts before the letters, as SQLite folds them to lower case.
    assert_eq!(sorted(nocase, &["b", "_", "A", "a", "B"]), ["_", "A", "a", "b", "B"].map(String::from));
    assert_eq!(nocase.compare("a ", "A"), Ordering::Greater);
    let nocase_pad = Collate::Text(TextRules { case: true, ascii: true, trailing_spaces: true, ..TextRules::EXACT });
    assert_eq!(nocase_pad.compare("a  ", "A"), Ordering::Equal);
    assert_eq!(nocase_pad.name(), "ci_ascii_pad");
}

/// The other forms of a letter (checked letter by letter on MySQL 8.4, MariaDB 11, SQL Server
/// 2022 and PostgreSQL 17): Greek's final `ς` is `σ` wherever case is ignored but in `citext`;
/// MySQL's and MariaDB's collations of Unicode's algorithm also take Hebrew's final letters,
/// the Arabic presentation forms, fullwidth letters, ligatures and superscripts for their
/// letters, and Hebrew's points and Arabic's vowel marks for accents.
#[test]
fn forms_of_a_letter() {
    let ci = Collate::Text(TextRules { case: true, ..TextRules::EXACT });
    let lower = Collate::Text(TextRules { case: true, forms: Forms::Lower, ..TextRules::EXACT });
    let uca = Collate::Text(TextRules { case: true, accents: true, forms: Forms::Compatible, ..TextRules::EXACT });
    let uca_as = Collate::Text(TextRules { case: true, forms: Forms::Compatible, ..TextRules::EXACT });
    let cs = Collate::Text(TextRules::EXACT);
    assert_eq!(ci.compare("ς", "σ"), Ordering::Equal);
    assert_eq!(ci.compare("ΟΔΟΣ", "οδος"), Ordering::Equal);
    assert_eq!(ci.compare("ς", "Σ"), Ordering::Equal);
    assert_ne!(lower.compare("ς", "σ"), Ordering::Equal);
    assert_eq!(lower.compare("Σ", "σ"), Ordering::Equal);
    assert_ne!(cs.compare("ς", "σ"), Ordering::Equal);
    for (form, letter) in [("ך", "כ"), ("ם", "מ"), ("ן", "נ"), ("ף", "פ"), ("ץ", "צ"), ("ﬁ", "fi"), ("Ａ", "a"), ("²", "2"), ("ﻫ", "ه"), ("שׁ", "ש"), ("ﺑ", "ب")]
    {
        assert_eq!(uca.compare(form, letter), Ordering::Equal, "{form} = {letter}");
        assert_ne!(ci.compare(form, letter), Ordering::Equal, "{form} = {letter} under ci");
    }
    // Where accents count, a point is one, and so is the long `ſ` against `s`.
    assert_ne!(uca_as.compare("שׁ", "ש"), Ordering::Equal);
    assert_eq!(uca_as.compare("ך", "כ"), Ordering::Equal);
    assert_ne!(uca_as.compare("ſ", "s"), Ordering::Equal);
    assert_eq!(uca.compare("ſ", "s"), Ordering::Equal);
    // Madda and hamza make other letters; a form that stands for a phrase or a lone mark stays.
    assert_ne!(uca.compare("ﺁ", "ا"), Ordering::Equal);
    assert_ne!(uca.compare("ﹰ", " "), Ordering::Equal);
    assert_eq!(sorted(uca, &["כ", "ך", "ב"]), ["ב", "כ", "ך"].map(String::from));
}

/// Where accents count but case does not, the accents of letters in the same place meet, left
/// to right, as on SQL Server 2022 (`Cyrillic_General_CI_AS`, `Latin1_General_100_CI_AS`,
/// `Greek_CI_AS`) and MySQL 8.4 (`utf8mb4_0900_as_ci`): the left of each pair sorts first. The
/// marks of Greek and Cyrillic letters once met the next letter of the other text, which comes
/// after every mark (B85).
#[test]
fn accents_of_letters_in_the_same_place() {
    let pairs = [("еж", "ёж"), ("её", "ёе"), ("αβ", "άβ"), ("αά", "άα"), ("aσ", "ăσ"), ("ab", "ăb"), ("eá", "éa"), ("елка", "ёлка")];
    for alphabet in [Alphabet::CodePoint, Alphabet::Unicode, Alphabet::Windows] {
        for forms in [Forms::Final, Forms::Compatible] {
            let ci = Collate::Text(TextRules { case: true, trailing_spaces: true, forms, alphabet, ..TextRules::EXACT });
            for (a, b) in pairs {
                assert_eq!(ci.compare(a, b), Ordering::Less, "{a} < {b}, {alphabet:?} {forms:?}");
                assert_eq!(ci.compare(b, a), Ordering::Greater, "{b} > {a}, {alphabet:?} {forms:?}");
            }
            assert_eq!(ci.compare("Её", "её"), Ordering::Equal);
        }
    }
    // Where accents are ignored, case comes next: `ёж` before `Еж`.
    let cs_ai = Collate::Text(TextRules { accents: true, alphabet: Alphabet::Windows, ..TextRules::EXACT });
    assert_eq!(cs_ai.compare("ёж", "Еж"), Ordering::Less);
}

/// The accents themselves weigh as in the family's accent-sensitive collation: `é` before `è`
/// and `ê` on both servers, `ă` before `ä` in Unicode's algorithm and after it in SQL Server's.
/// By code point the grave accent (U+0300) would come first.
#[test]
fn accents_in_the_servers_order() {
    let ci = |alphabet| Collate::Text(TextRules { case: true, alphabet, ..TextRules::EXACT });
    for alphabet in [Alphabet::Unicode, Alphabet::Windows] {
        assert_eq!(sorted(ci(alphabet), &["ê", "è", "é", "e"]), ["e", "é", "è", "ê"].map(String::from), "{alphabet:?}");
        assert_eq!(ci(alphabet).compare("éa", "èa"), Ordering::Less, "{alphabet:?}");
    }
    assert_eq!(ci(Alphabet::Unicode).compare("ă", "ä"), Ordering::Less);
    assert_eq!(ci(Alphabet::Windows).compare("ă", "ä"), Ordering::Greater);
    // PostgreSQL's `citext` has no such order: by code point.
    assert_eq!(ci(Alphabet::CodePoint).compare("è", "é"), Ordering::Less);
}

/// Every text collation is a total order over mixed texts (accents written apart and together,
/// letters taken for two, forms, case, marks on their own, spaces), or SQLite's sorts and
/// indexes break: each pair compares the other way round when swapped, and `a <= b <= c` gives
/// `a <= c` (equal only where both are).
#[test]
fn text_collations_are_total_orders() {
    const PARTS: &[&str] = &[
        "a", "A", "b", "z", " ", "ä", "Ä", "a\u{308}", "\u{308}", "\u{301}", "ß", "ss", "ẞ", "æ", "Æ", "ae", "ǽ", "œ", "þ", "th", "ĳ", "ȸ", "db", "ǆ", "Ǆ",
        "ø", "ł", "і", "ї", "и", "й", "ё", "е", "ŋ", "σ", "ς", "ά", "α", "ﬁ", "ך", "\u{5b8}", "ı", "ſ", "ẛ", "ŉ", "ʼ", "ꜳ", "ǖ", "ṻ", "é", "è", "ɐ",
    ];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let texts: Vec<String> = (0..150).map(|_| (0..next(4)).map(|_| PARTS[next(PARTS.len())]).collect()).collect();
    for collate in Collate::all().into_iter().filter(|c| matches!(c, Collate::Text(_))) {
        let order: Vec<Vec<Ordering>> = texts.iter().map(|a| texts.iter().map(|b| collate.compare(a, b)).collect()).collect();
        for i in 0..texts.len() {
            for j in 0..texts.len() {
                assert_eq!(order[i][j], order[j][i].reverse(), "{}: {:?} {:?}", collate.name(), texts[i], texts[j]);
                if order[i][j] == Ordering::Greater {
                    continue;
                }
                for k in (0..texts.len()).filter(|&k| order[j][k] != Ordering::Greater) {
                    let expected = if order[i][j] == Ordering::Equal && order[j][k] == Ordering::Equal { Ordering::Equal } else { Ordering::Less };
                    assert_eq!(order[i][k], expected, "{}: {:?} {:?} {:?}", collate.name(), texts[i], texts[j], texts[k]);
                }
            }
        }
    }
}
