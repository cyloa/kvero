//! The orders of [`Order`] against the texts their servers write.

use super::values::parse_record;
use super::*;

fn sorted(o: &Order, values: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = values.iter().map(|s| s.to_string()).collect();
    v.sort_by(|a, b| o.compare(a, b));
    v
}

fn labels(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

const CI: TextRules = TextRules { case: true, ..TextRules::EXACT };

#[test]
fn enums_in_their_declared_order() {
    let e = Order::enumeration(labels(&["sad", "ok", "happy"]), TextRules::EXACT);
    assert_eq!(sorted(&e, &["happy", "zzz", "sad", "ok", "", "Sad"]), ["sad", "ok", "happy", "", "Sad", "zzz"]);
    assert_eq!(e.compare("ok", "ok"), Ordering::Equal);
    // MySQL matches a text to a value by the column's collation.
    let m = Order::enumeration(labels(&["low", "mid", "high"]), CI);
    assert_eq!(m.compare("MID", "mid"), Ordering::Equal);
    assert_eq!(m.compare("HIGH", "mid"), Ordering::Greater);
    assert_eq!(sorted(&m, &["High", "LOW", "x", "mid"]), ["LOW", "mid", "High", "x"]);
    // No values at all, and an empty one.
    let none = Order::enumeration(Vec::new(), TextRules::EXACT);
    assert_eq!(none.compare("a", "b"), Ordering::Less);
    let empty = Order::enumeration(labels(&["b", "", "a"]), TextRules::EXACT);
    assert_eq!(sorted(&empty, &["a", "", "b"]), ["b", "", "a"]);
}

#[test]
fn sets_by_their_bits() {
    let s = Order::set(labels(&["a", "b", "c"]), CI);
    assert_eq!(sorted(&s, &["c", "a,b", "", "a", "b", "a,c", "nope", "A,B"]), ["", "a", "b", "a,b", "A,B", "c", "a,c", "nope"]);
    assert_eq!(s.compare("a,b", "B,A"), Ordering::Equal);
}

#[test]
fn names_carry_what_they_compare_by() {
    let orders = [
        Order::Network,
        Order::enumeration(labels(&["sad", "ok", "it's", "", "é_"]), TextRules::EXACT),
        Order::enumeration(Vec::new(), TextRules::EXACT),
        Order::enumeration(labels(&[""]), TextRules::EXACT),
        Order::set(labels(&["a", "b"]), TextRules { case: true, accents: true, trailing_spaces: true, ..TextRules::EXACT }),
        Order::array(Order::Bytes),
        Order::array(Order::Collate(Collate::Decimal)),
        Order::array(Order::Collate(Collate::Text(CI))),
        Order::array(Order::Network),
        Order::array(Order::enumeration(labels(&["x", "y"]), CI)),
        Order::Guid,
        Order::Box,
        Order::array(Order::Box),
        Order::Jsonb,
        Order::range(Order::Collate(Collate::Date)),
        Order::multirange(Order::Collate(Collate::Decimal)),
        Order::record(vec![Order::Collate(Collate::Decimal), Order::Bytes, Order::array(Order::enumeration(labels(&["a_b"]), CI))]),
        Order::record(vec![Order::record(vec![Order::Jsonb]), Order::range(Order::Bytes)]),
        Order::record(Vec::new()),
        Order::array(Order::record(vec![Order::Network])),
        Order::Collate(Collate::Text(TextRules { case: true, forms: crate::driver::Forms::Compatible, ..TextRules::EXACT })),
    ];
    for o in &orders {
        let name = o.name();
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "{name}");
        assert_eq!(Order::from_name(&name).as_ref(), Some(o), "{name}");
        assert_eq!(Order::from_name(&name.to_ascii_uppercase()).as_ref(), Some(o), "{name}");
    }
    assert_eq!(Order::enumeration(labels(&["sad", "ok"]), TextRules::EXACT).name(), "enum_x_736164_6f6b");
    assert_eq!(Order::set(labels(&["a"]), CI).name(), "set_ci_61");
    assert_eq!(Order::array(Order::Collate(Collate::Date)).name(), "array_date");
    assert_eq!(Order::record(vec![Order::Collate(Collate::Decimal), Order::Bytes]).name(), "record_7_decimal_6_binary");
    for nope in ["enum", "enum_q_61", "enum_x_6", "enum_x_zz", "array_", "array_nope", "nothing", "set_x_ff", "record_9_decimal", "record_x_inet", "range_"] {
        assert_eq!(Order::from_name(nope), None, "{nope}");
    }
}

#[test]
fn addresses_as_postgresql_orders_them() {
    let n = Order::Network;
    // `network_cmp`: IPv4 first; then the bits both masks cover; then the shorter mask; then
    // the address.
    assert_eq!(
        sorted(&n, &["::1", "10.0.0.1", "9.0.0.1", "192.168.1.0/24", "10.0.0.0/8", "10.0.0.1/8", "10.0.0.0/16", "nonsense", "::ffff:1.2.3.4", "0.0.0.0/0"]),
        ["0.0.0.0/0", "9.0.0.1", "10.0.0.0/8", "10.0.0.1/8", "10.0.0.0/16", "10.0.0.1", "192.168.1.0/24", "::1", "::ffff:1.2.3.4", "nonsense"]
    );
    assert_eq!(n.compare("10.0.0.1", "10.0.0.1/32"), Ordering::Equal);
    assert_eq!(n.compare("2001:db8::/32", "2001:0db8:0000::/32"), Ordering::Equal);
    assert_eq!(n.compare("::/0", "::"), Ordering::Less);
    for nope in ["10.0.0.1/33", "::1/129", "10.0.0", "10.0.0.1/", "10.0.0.1/a"] {
        assert_eq!(n.compare(nope, "255.255.255.255"), Ordering::Greater, "{nope}");
    }
}

#[test]
fn arrays_are_read_as_postgresql_writes_them() {
    let a = PgArray::parse(r#"{1,NULL,"NULL","a \"b\"",  c d ,"",\,}"#, b',').unwrap();
    let items: Vec<Option<&str>> = a.items.iter().map(|i| i.as_deref()).collect();
    assert_eq!(items, [Some("1"), None, Some("NULL"), Some("a \"b\""), Some("c d"), Some(""), Some(",")]);
    assert_eq!((a.dims, a.lower), (vec![7], vec![1]));
    let m = PgArray::parse("[0:1][-1:1]={{1,2,3},{4,5,6}}", b',').unwrap();
    assert_eq!((m.items.len(), m.dims, m.lower), (6, vec![2, 3], vec![0, -1]));
    let e = PgArray::parse("{}", b',').unwrap();
    assert_eq!((e.items.len(), e.dims.len()), (0, 0));
    for nope in ["", "{", "{1,}", "{1,{2}}", "{{1},2}", "{{1,2},{3}}", "{{}}", "[1:3]={1,2}", "[1:2]={}", "{1} x", "1", "{\"a}"] {
        assert_eq!(PgArray::parse(nope, b','), None, "{nope}");
    }
}

#[test]
fn arrays_as_postgresql_orders_them() {
    let ints = Order::array(Order::Collate(Collate::Decimal));
    assert_eq!(
        sorted(&ints, &["{10}", "{9}", "{1,2}", "{}", "{1,NULL}", "{1}", "{{1,2}}", "{{1},{2}}", "[0:1]={1,2}", "{1,2,3}", "nope", "{-1.5e3}"]),
        ["{}", "{-1.5e3}", "{1}", "[0:1]={1,2}", "{1,2}", "{{1,2}}", "{{1},{2}}", "{1,2,3}", "{1,NULL}", "{9}", "{10}", "nope"]
    );
    assert_eq!(ints.compare("{1,NULL}", "{1, null}"), Ordering::Equal);
    assert_eq!(ints.compare("{1.0}", "{1}"), Ordering::Equal);
    let texts = Order::array(Order::Bytes);
    assert_eq!(sorted(&texts, &[r#"{"b c"}"#, "{a}", "{B}", r#"{"NULL"}"#, "{NULL}"]), [r#"{B}"#, r#"{"NULL"}"#, "{a}", r#"{"b c"}"#, "{NULL}"]);
    let ci = Order::array(Order::Collate(Collate::Text(CI)));
    assert_eq!(ci.compare("{A,b}", "{a,B}"), Ordering::Equal);
}

#[test]
fn elements_by_their_kind() {
    assert_eq!(Order::element(ColumnKind::Float, TextRules::EXACT), Order::Collate(Collate::Decimal));
    assert_eq!(Order::element(ColumnKind::Date, TextRules::EXACT), Order::Collate(Collate::Date));
    assert_eq!(Order::element(ColumnKind::Text, TextRules::EXACT), Order::Bytes);
    assert_eq!(Order::element(ColumnKind::Text, CI), Order::Collate(Collate::Text(CI)));
    assert_eq!(Order::element(ColumnKind::Bool, TextRules::EXACT), Order::Bytes);
}

#[test]
fn guids_as_sql_server_orders_them() {
    let g = Order::Guid;
    // Checked on SQL Server 2022: the last six bytes decide first, then bytes 8 and 9, then 7
    // and 6, 5 and 4, and 3 to 0, as the text counts them.
    let written = [
        "00000000-0000-0000-0000-010000000000",
        "01000000-0000-0000-0000-000000000000",
        "00000001-0000-0000-0000-000000000000",
        "00000000-0100-0000-0000-000000000000",
        "00000000-0001-0000-0000-000000000000",
        "00000000-0000-0100-0000-000000000000",
        "00000000-0000-0001-0000-000000000000",
        "00000000-0000-0000-0100-000000000000",
        "00000000-0000-0000-0001-000000000000",
        "00000000-0000-0000-0000-000000000001",
        "00000000-0000-0000-0000-000000000000",
        "00000000-0000-0000-0000-000100000000",
        "nope",
    ];
    assert_eq!(
        sorted(&g, &written),
        [
            "00000000-0000-0000-0000-000000000000",
            "01000000-0000-0000-0000-000000000000",
            "00000001-0000-0000-0000-000000000000",
            "00000000-0100-0000-0000-000000000000",
            "00000000-0001-0000-0000-000000000000",
            "00000000-0000-0100-0000-000000000000",
            "00000000-0000-0001-0000-000000000000",
            "00000000-0000-0000-0001-000000000000",
            "00000000-0000-0000-0100-000000000000",
            "00000000-0000-0000-0000-000000000001",
            "00000000-0000-0000-0000-000100000000",
            "00000000-0000-0000-0000-010000000000",
            "nope",
        ]
    );
    assert_eq!(g.compare("6F9619FF-8B86-D011-B42D-00C04FC964FF", "{6f9619ff-8b86-d011-b42d-00c04fc964ff}"), Ordering::Equal);
    assert_eq!(g.compare("6f9619ff8b86d011b42d00c04fc964ff", "0"), Ordering::Greater, "no uuid without its dashes");
}

#[test]
fn boxes_by_area_and_their_arrays_by_semicolons() {
    let b = Order::Box;
    assert_eq!(b.compare("(1,1),(0,0)", "(2,0.5),(0,0)"), Ordering::Equal);
    assert_eq!(b.compare("(1,1),(0,0)", "(3,3),(2,2)"), Ordering::Equal);
    assert_eq!(b.compare("(1,1),(0,0)", "(2,2),(0,0)"), Ordering::Less);
    assert_eq!(b.compare("((2,2),(0,0))", "2,2,0,0"), Ordering::Equal);
    assert_eq!(b.compare("(1,1)", "(0,0),(0,0)"), Ordering::Greater, "a point is no box");
    let boxes = Order::array(Order::Box);
    assert_eq!(boxes.compare("{(1,1),(0,0);(2,2),(0,0)}", "{(1,1),(0,0);(4,1),(0,0)}"), Ordering::Equal);
    assert_eq!(boxes.compare("{(1,1),(0,0)}", "{(1,1),(0,0);(2,2),(0,0)}"), Ordering::Less);
    assert_eq!(boxes.compare("{(3,3),(0,0)}", "{(1,1),(0,0);(2,2),(0,0)}"), Ordering::Greater);
}

#[test]
fn ranges_as_postgresql_orders_them() {
    let ints = Order::range(Order::Collate(Collate::Decimal));
    // As PostgreSQL 17 sorts them.
    assert_eq!(
        sorted(&ints, &["[1,)", "[1,5)", "[1,3)", "(,5)", "[0,9)", "empty", "(,)", "nope"]),
        ["empty", "(,5)", "(,)", "[0,9)", "[1,3)", "[1,5)", "[1,)", "nope"]
    );
    assert_eq!(sorted(&ints, &["(1,5]", "(1,5)", "[1,)", "[1,5]", "[1,5)", "(,5]"]), ["(,5]", "[1,5)", "[1,5]", "[1,)", "(1,5)", "(1,5]"]);
    assert_eq!(ints.compare("[1.0,5)", "[1,5)"), Ordering::Equal);
    assert_eq!(ints.compare("EMPTY", "empty"), Ordering::Equal);
    let stamps = Order::range(Order::Collate(Collate::Timestamp));
    assert_eq!(stamps.compare(r#"["2024-01-01 00:00:00","2024-02-01 00:00:00")"#, "[2024-01-01,2024-02-01)"), Ordering::Equal);
    let texts = Order::range(Order::Bytes);
    assert_eq!(texts.compare(r#"["a,b",c)"#, r#"["a,b","c")"#), Ordering::Equal);
    assert_eq!(texts.compare(r#"["a\"b",)"#, r#"["a""b",)"#), Ordering::Equal);
    let multi = Order::multirange(Order::Collate(Collate::Decimal));
    assert_eq!(sorted(&multi, &["{[1,4)}", "{[1,3),[5,7)}", "{[0,1)}", "{}", "{[1,3)}"]), ["{}", "{[0,1)}", "{[1,3)}", "{[1,3),[5,7)}", "{[1,4)}"]);
    for nope in ["[1,5", "1,5)", "[1)", "{[1,2)", "{[1,2);[3,4)}"] {
        assert_eq!(ints.compare(nope, "[9,10)").max(multi.compare(nope, "{}")), Ordering::Greater, "{nope}");
    }
}

#[test]
fn composite_values_field_by_field() {
    let pair = Order::record(vec![Order::Collate(Collate::Decimal), Order::Bytes, Order::Collate(Collate::Date)]);
    let read = |s| parse_record(s).unwrap().into_iter().map(|f| f.map(|c| c.into_owned())).collect::<Vec<_>>();
    assert_eq!(read(r#"(1,"a b",)"#), [Some("1".into()), Some("a b".into()), None]);
    assert_eq!(read(r#"(,"x""y\\z",2024-01-01)"#), [None, Some(r#"x"y\z"#.into()), Some("2024-01-01".into())]);
    assert_eq!(read(r#"(1,"",)"#), [Some("1".into()), Some(String::new()), None]);
    // A NULL field after every value, as `record_cmp` has it.
    assert_eq!(pair.compare("(1,a,)", "(1,a,2024-01-01)"), Ordering::Greater);
    assert_eq!(pair.compare("(,a,)", "(1,a,)"), Ordering::Greater);
    assert_eq!(pair.compare("(10,a,)", "(9,b,)"), Ordering::Greater, "numbers as numbers");
    assert_eq!(pair.compare("(1.0,a,)", "(1,a,)"), Ordering::Equal);
    assert_eq!(pair.compare("(1,a)", "(1,a,)"), Ordering::Greater, "two fields are no value of three");
    // Inside an array, quoted, and nested.
    let lists = Order::array(pair.clone());
    assert_eq!(lists.compare(r#"{"(1,\"a,b\",)"}"#, r#"{"(1,\"a,b\",)"}"#), Ordering::Equal);
    assert_eq!(lists.compare(r#"{"(1,a,)"}"#, r#"{"(2,a,)"}"#), Ordering::Less);
    let outer = Order::record(vec![pair, Order::Bytes]);
    assert_eq!(outer.compare(r#"("(1,a,)",x)"#, r#"("(2,a,)",a)"#), Ordering::Less);
}

#[test]
fn jsonb_as_postgresql_orders_it() {
    let j = Order::Jsonb;
    // As PostgreSQL 17 sorts them; strings by bytes, as its collation `C` does.
    let server = [
        "[]", "null", "\"a\"", "\"ab\"", "\"b\"", "\"x\"", "-0.5", "1.0", "1", "5", "false", "true", "[null]", "[\"a\"]", "[5]", "[true]", "[[]]", "[{}]",
        "[1, 2]", "{}", "{\"a\": \"x\"}", "{\"a\": 1}", "{\"a\": [1]}", "{\"aa\": 1}", "{\"b\": 1}", "{\"a\": 1, \"b\": 2}",
    ];
    let mut shuffled: Vec<&str> = server.to_vec();
    shuffled.reverse();
    shuffled.swap(3, 17);
    shuffled.push("{nope");
    let mut want: Vec<String> = server.iter().map(|s| s.to_string()).collect();
    want.push("{nope".into());
    let mut got = sorted(&j, &shuffled);
    // `1.0` and `1` are equal; the sort keeps them as they came.
    let one = got.iter().position(|s| s == "1").unwrap();
    if got[one + 1] == "1.0" {
        got.swap(one, one + 1);
    }
    assert_eq!(got, want);
    assert_eq!(j.compare(r#"{"b":1,"a":2}"#, r#"{"a": 2, "b": 1}"#), Ordering::Equal);
    assert_eq!(j.compare(r#"{"a":1,"a":2}"#, r#"{"a": 2}"#), Ordering::Equal, "the last of equal keys");
    assert_eq!(j.compare(r#""\u00e4\ud83d\ude00""#, "\"ä😀\""), Ordering::Equal);
    for nope in ["", "[1,]", "{\"a\"}", "01", "1.", "tru", "\"a", "[1] 2"] {
        assert_eq!(j.compare(nope, "{\"z\": 1, \"zz\": 2, \"zzz\": 3}"), Ordering::Greater, "{nope}");
    }
}

#[test]
fn money_arrays_are_written_back_with_their_elements_mapped() {
    let plain = |s: &str| map_array_elements(s, |e| Some(e.replace(['$', ','], "")));
    assert_eq!(plain(r#"{$10.50,-$3.00,"$1,234.50",NULL}"#).as_deref(), Some("{10.50,-3.00,1234.50,NULL}"));
    assert_eq!(plain("[0:1][1:2]={{$1,$2},{$3,$4}}").as_deref(), Some("[0:1][1:2]={{1,2},{3,4}}"));
    assert_eq!(plain("{}").as_deref(), Some("{}"));
    assert_eq!(map_array_elements("{a b,\"c\"}", |e| Some(e.to_string())).as_deref(), Some(r#"{"a b",c}"#));
    assert_eq!(map_array_elements("{x}", |_| None), None);
    assert_eq!(plain("nope"), None);
}

/// Every rules value an enum or set can come with reads back from its collation's name: the
/// MySQL and MariaDB collations (`utf8mb4_0900_as_cs` ignores neither case nor accents, but
/// keeps Unicode's forms and alphabet, which only apply where case or accents are ignored), SQL
/// Server's, and every other combination, so a pinned column never names a collation Local
/// cannot make.
#[test]
fn enum_and_set_names_read_back_under_every_rules() {
    use crate::driver::{Alphabet, Forms};
    let mut all = Vec::new();
    for bits in 0..16u8 {
        for forms in [Forms::Lower, Forms::Final, Forms::Compatible] {
            for alphabet in [Alphabet::CodePoint, Alphabet::Unicode, Alphabet::Windows, Alphabet::General] {
                let (case, accents, trailing_spaces, ascii) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
                all.push(TextRules { case, accents, trailing_spaces, ascii, forms, alphabet });
            }
        }
    }
    for rules in all {
        for o in [Order::enumeration(labels(&["sad", "ok"]), rules), Order::set(labels(&["a", "b"]), rules)] {
            let name = o.name();
            assert_eq!(Order::from_name(&name).as_ref(), Some(&o), "{name} of {rules:?}");
        }
    }
    let as_cs = TextRules { forms: Forms::Compatible, alphabet: Alphabet::Unicode, ..TextRules::EXACT };
    assert_eq!(Order::enumeration(labels(&["sad", "ok"]), as_cs).name(), "enum_x_736164_6f6b");
    assert_eq!(Order::set(labels(&["a", "b"]), as_cs).name(), "set_x_61_62");
}

/// A text nested deeper than a value of its type can be (any text a user writes into a pinned
/// column, a collation name typed into a query) is no value, and reading it does not overflow
/// the stack: an array has at most PostgreSQL's 6 dimensions, `jsonb` 512 levels, and a
/// collation's name 32 orders within orders. The texts are read in a child process on a thread
/// of a main thread's 8 MiB, so a regression fails this test instead of aborting every other.
#[test]
fn texts_nested_too_deep_are_no_values() {
    if std::env::var_os("KVERO_TEST_DEEP_NESTING").is_none() {
        let exe = std::env::current_exe().unwrap();
        let st = std::process::Command::new(exe)
            .args(["--exact", "collate::order::tests::texts_nested_too_deep_are_no_values", "--nocapture"])
            .env("KVERO_TEST_DEEP_NESTING", "1")
            .status()
            .unwrap();
        assert!(st.success(), "the child ended with {st}");
        return;
    }
    let read = std::thread::Builder::new().stack_size(8 << 20).spawn(|| {
        let ints = Order::array(Order::Collate(Collate::Decimal));
        let deep = "{".repeat(1_000_000);
        assert_eq!(ints.compare(&deep, "{1}"), Ordering::Greater);
        assert_eq!(ints.compare("{{{{{{1}}}}}}", "{{{{{{{1}}}}}}}"), Ordering::Less, "6 dimensions are an array, 7 none");
        assert_eq!(ints.compare("{{{{{{1}}}}}}", "{{{{{{2}}}}}}"), Ordering::Less);
        let in_record = Order::record(vec![ints.clone()]);
        assert_eq!(in_record.compare(&format!("(\"{deep}\")"), "({1})"), Ordering::Greater);
        let in_range = Order::range(ints.clone());
        assert_eq!(in_range.compare(&format!("[\"{deep}\",)"), "[{1},)"), Ordering::Greater);
        assert_eq!(Order::Jsonb.compare(&"[".repeat(1_000_000), "1"), Ordering::Greater);
        assert_eq!(Order::Jsonb.compare(&"{\"a\":".repeat(1_000_000), "1"), Ordering::Greater);
        let deep_name = format!("{}decimal", "array_".repeat(1_000_000));
        assert_eq!(Order::from_name(&deep_name), None);
        let deep_record = format!("{}decimal", "record_".repeat(1_000_000));
        assert_eq!(Order::from_name(&deep_record), None);
        let nested = (0..31).fold(Order::Collate(Collate::Decimal), |o, i| if i % 2 == 0 { Order::array(o) } else { Order::record(vec![o]) });
        assert_eq!(Order::from_name(&nested.name()), Some(nested.clone()));
        assert_eq!(Order::from_name(&Order::array(nested).name()), None);
    });
    read.unwrap().join().unwrap();
}
