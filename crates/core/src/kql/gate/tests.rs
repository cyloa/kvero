use super::super::names::written_names;
use super::super::sources::walk;
use super::*;

/// The hardening review of 2026-12-03 (F1, F3): the server reads a typed literal raw up to the first
/// `)` after it, wherever that is, and a run of letters and digits that starts with a digit
/// as one name unless it is all a number. Kustainer ran the `| extend` of each `Literal` case
/// while the check read it as a string or a comment. The MCP client's text is held to what
/// both read alike: strings closed, brackets in pairs, a literal that ends where the server's
/// does, no number run into a name, names in ASCII.
#[test]
fn the_mcp_gate_refuses_what_the_server_reads_otherwise() {
    let cases: &[(&str, Option<Refusal>)] = &[
        ("print a = datetime('2020-01-01) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = datetime(```2020) | extend SENT = 1 // ```)", Some(Refusal::Literal)),
        ("print a = long('1) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = bool(['x) | extend SENT = 1 | project x = ['])", Some(Refusal::Literal)),
        ("print a = time(\n'1) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = guid(", Some(Refusal::Literal)),
        // Space or a comment before the `(`: no literal to the server, held to the rule all the same.
        ("print a = datetime ('1) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = long\t\n('1) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = int // c\n('1) | extend SENT = 1 // ')", Some(Refusal::Literal)),
        ("print a = bool (true)", None),
        ("print a = datetime(2020-01-01), b = timespan(1d), c = long(-1), d = bool(true), e = real(-inf)", None),
        ("print a = datetime(x)", None),
        // No literal word: the string is a string to both.
        ("print a = todatetime('2020-01-01) // x')", None),
        ("print a = 'abc", Some(Refusal::OpenString)),
        ("print a = 'a\\'", Some(Refusal::OpenString)),
        ("print a = 'a'\n| extend b = \"b", Some(Refusal::OpenString)),
        ("print a = ```abc", Some(Refusal::OpenString)),
        ("print a = ```a\nb```, b = @'c''d', c = h'e', d = ~~~f~~~", None),
        ("print a = (1", Some(Refusal::Brackets)),
        ("print a = (1]", Some(Refusal::Brackets)),
        ("print a = 1)", Some(Refusal::Brackets)),
        ("print a = dynamic({'a': [1, (2)]})", None),
        ("print a = 1.5x", Some(Refusal::Name)),
        ("print a = 1.5.5", Some(Refusal::Name)),
        ("print a = 1.5['x']", Some(Refusal::Name)),
        ("print ä = 1", Some(Refusal::Name)),
        ("print a = 1 € 2", Some(Refusal::Name)),
        ("print\u{a0}a = 1", Some(Refusal::Name)),
        ("print a = 1\u{3000}", Some(Refusal::Name)),
        ("print a = 'ä', ['ä'] = 1 // ä", None),
        ("print a = 1abc, b = 1e1d, c = 1mins", None),
    ];
    for (block, want) in cases {
        assert_eq!(unclear(block), *want, "{block}");
    }
    let nested = |n: usize| format!("print a = {}1{}", "(".repeat(n), ")".repeat(n));
    assert_eq!(unclear(&nested(MAX_NESTING)), None);
    assert_eq!(unclear(&nested(MAX_NESTING + 1)), Some(Refusal::Brackets));
}

/// The steps of the gate in their order, each refusal before the steps after it, and the
/// block that may run as a range of the whole text.
#[test]
fn the_gate_refuses_in_its_order() {
    // The length first, before the characters are read.
    let long = format!("T | where a == '\u{202e}{}'", "x".repeat(MAX_LEN));
    assert_eq!(gate(&long), Err(Refusal::TooLong));
    assert_eq!(gate("T | take 1\u{200b}"), Err(Refusal::Characters));
    assert_eq!(gate(""), Err(Refusal::Empty));
    assert_eq!(gate("T | take 1\n\nU | take 1"), Err(Refusal::Blocks));
    // A string still open, before what the block reaches.
    assert_eq!(gate("T | evaluate pivot(a) | where b == 'x"), Err(Refusal::OpenString));
    // What the block reaches, before it is found to be two queries.
    assert_eq!(gate("T | evaluate pivot(a); U"), Err(Refusal::Plugin));
    assert_eq!(gate("T; U"), Err(Refusal::Batch));
    // A place the walk cannot read for certain comes last: the more telling refusal first.
    assert_eq!(gate("T | join kind=-(1) U on a"), Err(Refusal::Unclear));
    assert_eq!(gate("T | join kind=-(1) U on a; U"), Err(Refusal::Batch));
    // The block that may run, as a range of the whole text: its lines, comments too.
    let text = "\n// the failed ones\nT | where ok == false\n\n";
    let block = gate(text).expect("one query").block();
    assert_eq!(&text[block], "// the failed ones\nT | where ok == false");
}

/// What the gate read of a text it takes comes with it: the names the text reads tables by and
/// every name it writes, the same as a reading of the whole text gives (the blank lines and
/// comment-only blocks around the block hold no names), read once with the gate's own steps.
#[test]
fn a_text_the_gate_takes_comes_with_what_it_read() {
    let texts = [
        "T | take 1",
        "// the tables\n\nlet t = AppRequests;\nt | union (print x = 1) | as R | join kind=inner (R) on Name | lookup ['My Logs'] on Name\n\n// done",
        "T | where a in (U) | extend y = toscalar(V | count), z = ['Piv' 'otF']",
        "let f = (x:(*)) { x | count };\nf(Logins) | where Secret == 'x' // Hidden",
        "T | evaluate ipv4_lookup(Ranges, ip, network) | where ['a\\x62'] > 1",
    ];
    for text in texts {
        let a = gate(text).unwrap_or_else(|why| panic!("{text}: {why:?}"));
        let whole = walk(CodeBuf::new(text).code());
        assert_eq!(whole.refusal, None, "{text}");
        assert_eq!(a.sources(), whole.sources, "{text}");
        assert_eq!(a.written(), written_names(text), "{text}");
    }
    let a = gate("let t = AppRequests;\nt | union AppTraces, (T1 | join (U) on a) | where b in (U)").unwrap();
    assert_eq!(a.sources(), ["AppRequests", "AppTraces", "T1", "U"]);
    let a = gate("T | where ['a\\x62'] == x").unwrap();
    let written: Vec<(&str, bool)> = a.written().iter().map(|n| (n.text.as_str(), n.exact)).collect();
    assert_eq!(written, [("T", true), ("where", true), ("ab", false), ("x", true)]);
}

/// A text the gate refuses has no [`Analysis`], so nothing can read the tables of one: the walk
/// stops being complete at the first place it refuses, and what it found on its way would pass
/// for all of them (`PivotF() | union T` calls `PivotF` and reads `T`). Here the walk alone
/// finds tables in each text the gate refuses.
#[test]
fn a_text_the_gate_refuses_reads_no_tables() {
    for (text, why) in [
        ("PivotF() | union T", Refusal::Function),
        ("T | union U* | join (V) on a", Refusal::Wildcard),
        ("T | join kind=-(1) U on a", Refusal::Unclear),
        ("T | evaluate pivot(a) | union U", Refusal::Plugin),
        ("T; U", Refusal::Batch),
        ("T | union U\n\nV | take 1", Refusal::Blocks),
        ("T | union U | where a == 'x", Refusal::OpenString),
    ] {
        assert_eq!(gate(text), Err(why), "{text}");
        let block = &text[..text.find("\n\n").unwrap_or(text.len())];
        assert!(!walk(CodeBuf::new(block).code()).sources.is_empty(), "the walk alone finds tables in {text:?}");
    }
}

/// The gate holds every text to the rule for characters that the MCP client's SQL is held to
/// too: no caller can leave it out. A character that reorders, hides or breaks what the user
/// approves is refused wherever it stands, in a string or a comment as well; one that shows as
/// itself is not.
#[test]
fn the_gate_refuses_unclear_characters_itself() {
    for text in [
        "T | where b == 'a\u{202e}b'",
        "T // \u{2066}x\u{2069}\n| take 1",
        "T | where b == ['\u{200b}']",
        "T\u{feff} | take 1",
        "T | take 1\r| union PivotF",
        "T | take 1\u{2028}| union PivotF",
        "T | where b == '\u{0}'",
        "T | where b == 'a\u{a0}b'",
        "T\u{85}| take 1",
    ] {
        assert_eq!(gate(text), Err(Refusal::Characters), "{text:?}");
    }
    for text in ["T | where b == 'ä€😀'", "T\r\n| take 1", "T\t| take 1 // ß"] {
        assert!(gate(text).is_ok(), "{text:?}");
    }
}
