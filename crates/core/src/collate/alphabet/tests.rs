use std::cmp::Ordering;

use super::super::Collate;
use crate::driver::{Alphabet, Forms, TextRules};

/// The rules the drivers read from each collation of `letters.tsv` and `words.tsv`, and how many
/// pairs of its letters and of its words Local orders otherwise than the server (PLAN section 9,
/// known limits); `words.tsv` alone has the last two.
const COLLATIONS: &[(&str, TextRules, usize, usize)] = &[
    ("utf8mb4_0900_ai_ci", uca(true), 10_171, 0),
    ("utf8mb4_0900_as_ci", uca(false), 10_603, 0),
    ("utf8mb4_unicode_ci", older(Alphabet::Unicode400), 32_348, 210),
    ("mariadb_utf8mb4_unicode_ci", older(Alphabet::Unicode400), 32_348, 210),
    ("utf8mb4_unicode_520_ci", older(Alphabet::Unicode520), 24_422, 7),
    ("mariadb_utf8mb4_unicode_520_ci", older(Alphabet::Unicode520), 24_422, 7),
    ("utf8mb4_general_ci", TextRules { case: true, accents: true, trailing_spaces: true, alphabet: Alphabet::General, ..TextRules::EXACT }, 19_804, 1_586),
    ("utf8mb4_uca1400_ai_ci", uca(true), 38_817, 0),
    ("utf8mb4_uca1400_as_ci", uca(false), 39_015, 0),
    ("Latin1_General_100_CI_AI", windows(true, true), 11_318, 392),
    ("Latin1_General_100_CI_AS", windows(true, false), 19_548, 424),
    ("SQL_Latin1_General_CP1_CI_AS", windows(true, false), 235_702, 7_530),
    ("Latin1_General_CI_AI", windows(true, true), 229_805, 7_554),
    ("Cyrillic_General_100_CI_AI", windows(true, true), 11_318, 392),
    ("Cyrillic_General_CI_AS", windows(true, false), 235_702, 7_530),
    ("Latin1_General_100_CS_AI", windows(false, true), 0, 413),
    ("Greek_CI_AS", windows(true, false), 0, 7_530),
];

/// The older versions of the algorithm (`utf8mb4_unicode_ci`), which pad with spaces.
const fn older(alphabet: Alphabet) -> TextRules {
    TextRules { case: true, accents: true, trailing_spaces: true, forms: Forms::Compatible, alphabet, ..TextRules::EXACT }
}

const fn uca(accents: bool) -> TextRules {
    TextRules { case: true, accents, forms: Forms::Compatible, alphabet: Alphabet::Unicode, ..TextRules::EXACT }
}

const fn windows(case: bool, accents: bool) -> TextRules {
    TextRules { case, accents, trailing_spaces: true, alphabet: Alphabet::Windows, ..TextRules::EXACT }
}

/// The servers' answers in `file` (`letters.tsv` or `words.tsv`): the collations, and each text
/// with its rank under each (equal texts share one). A letter is written as its code point, a
/// word as its UTF-8 in hexadecimal.
fn answers(file: &str) -> (Vec<String>, Vec<(String, Vec<u32>)>) {
    let mut lines = file.lines();
    let names = lines.next().expect("a header").split('\t').skip(1).map(String::from).collect();
    let rows = lines
        .map(|line| {
            let mut fields = line.split('\t');
            let text = fields.next().expect("a text");
            let text = match text.parse::<u32>() {
                Ok(cp) if file.starts_with("cp\t") => char::from_u32(cp).expect("a letter").to_string(),
                _ => {
                    let bytes = (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hexadecimal")).collect();
                    String::from_utf8(bytes).expect("UTF-8")
                }
            };
            (text, fields.map(|f| f.parse::<u32>().expect("a number")).collect())
        })
        .collect();
    (names, rows)
}

/// How many pairs of `texts` `ranks` and `collate` order differently (one calls them equal and
/// the other not, or they disagree on which comes first).
fn differing_pairs(collate: Collate, texts: &[String], ranks: &[u32]) -> usize {
    let mut order: Vec<usize> = (0..texts.len()).collect();
    order.sort_by(|&a, &b| collate.compare(&texts[a], &texts[b]));
    let mut local = vec![0u32; texts.len()];
    for w in 1..order.len() {
        let step = u32::from(collate.compare(&texts[order[w - 1]], &texts[order[w]]) != Ordering::Equal);
        local[order[w]] = local[order[w - 1]] + step;
    }
    let mut differ = 0;
    for i in 0..texts.len() {
        for j in i + 1..texts.len() {
            differ += usize::from(ranks[i].cmp(&ranks[j]) != local[i].cmp(&local[j]));
        }
    }
    differ
}

/// The differing pairs of `file` under each collation of [`COLLATIONS`] it has, by code point
/// and now, and the collations whose count is not `expected`'s.
fn count(file: &str, expected: impl Fn(&(&str, TextRules, usize, usize)) -> usize) -> (Vec<String>, Vec<&'static str>) {
    let (names, rows) = answers(file);
    let texts: Vec<String> = rows.iter().map(|(t, _)| t.clone()).collect();
    let mut report = Vec::new();
    let mut wrong = Vec::new();
    for collation in COLLATIONS {
        let (name, rules, ..) = *collation;
        let Some(column) = names.iter().position(|n| n == name) else { continue };
        let ranks: Vec<u32> = rows.iter().map(|(_, r)| r[column]).collect();
        let by_code_point = differing_pairs(Collate::Text(TextRules { alphabet: Alphabet::CodePoint, ..rules }), &texts, &ranks);
        let differ = differing_pairs(Collate::Text(rules), &texts, &ranks);
        report.push(format!("{name}: {by_code_point} -> {differ}"));
        if differ != expected(collation) {
            wrong.push(name);
        }
    }
    (report, wrong)
}

/// The letters of `letters.tsv` (Latin, Greek, Cyrillic, Armenian, Hebrew, Arabic, Georgian),
/// one against the other, as each server collation orders them. The counts are PLAN's.
#[test]
fn letters_sort_as_on_the_servers() {
    let (report, wrong) = count(include_str!("letters.tsv"), |c| c.2);
    assert!(wrong.is_empty(), "{wrong:?} changed; differing pairs by code point -> now:\n{}", report.join("\n"));
}

/// The words of `words.tsv`, one against the other, as each server collation orders them: the
/// letters taken for two in words that tell where they sort and how their accents and case
/// compare (`æb` and `az`, `Æ` and `AE`), and accents of letters in the same place (`её` and
/// `ёе`). The counts are PLAN's.
#[test]
fn words_sort_as_on_the_servers() {
    let (report, wrong) = count(include_str!("words.tsv"), |c| c.3);
    assert!(wrong.is_empty(), "{wrong:?} changed; differing pairs by code point -> now:\n{}", report.join("\n"));
}

#[test]
fn letters_beyond_the_basic_alphabet() {
    for alphabet in [Alphabet::Unicode, Alphabet::Windows] {
        let ci_ai = Collate::Text(TextRules { case: true, accents: true, alphabet, ..TextRules::EXACT });
        let sorted = |values: &[&'static str]| {
            let mut v: Vec<&'static str> = values.to_vec();
            v.sort_by(|a, b| ci_ai.compare(a, b));
            v
        };
        // Ukrainian `і` right after `и`, `ї` with it (it is `і` with an accent).
        assert_eq!(sorted(&["я", "й", "і", "и", "ї"]), ["и", "і", "ї", "й", "я"], "{alphabet:?}");
        // A word goes by its first letter: `ŋa` after every word of `n`.
        assert_eq!(sorted(&["o", "ŋa", "nz", "n"]), ["n", "nz", "ŋa", "o"], "{alphabet:?}");
        assert_eq!(sorted(&["u", "ŧ", "Tz", "t"]), ["t", "Tz", "ŧ", "u"], "{alphabet:?}");
        // The same letters after the same text compare as the letters.
        assert_eq!(ci_ai.compare("Київ", "Кийв"), Ordering::Less, "{alphabet:?}");
        assert_eq!(ci_ai.compare("Kraków", "krakow"), Ordering::Equal, "{alphabet:?}");
    }
    // `þ` sorts after `z` in Unicode's algorithm; SQL Server's takes it for `th`.
    let by = |alphabet| Collate::Text(TextRules { case: true, accents: true, alphabet, ..TextRules::EXACT });
    assert_eq!(by(Alphabet::Unicode).compare("þ", "z"), Ordering::Greater);
    assert_eq!(by(Alphabet::Windows).compare("þ", "u"), Ordering::Less);
    // By code point, `і` comes after `я`.
    assert_eq!(by(Alphabet::CodePoint).compare("і", "я"), Ordering::Greater);
}

/// Letters the servers take for two compare as those two at the letter level (B84): MySQL 8.4's
/// `utf8mb4_0900_ai_ci` has `'æ' = 'ae'`, `'œ' = 'oe'`, `'ȸ' = 'db'`, `'ʦ' = 'ts'`, `'ꜳ' = 'aa'`
/// and `STRCMP('æb', 'az')` -1; SQL Server 2022's `Latin1_General_100_CI_AI` `N'æ' = N'ae'`,
/// `N'œ' = N'oe'`, `N'ĳ' = N'ij'`, `N'þ' = N'th'`, `N'ȸ' = N'db'`, `N'æb' < N'az'` and
/// `N'þb' < N'tz'`. They once sorted as one letter after their first.
#[test]
fn letters_taken_for_two() {
    let ai = |alphabet, forms| Collate::Text(TextRules { case: true, accents: true, trailing_spaces: true, forms, alphabet, ..TextRules::EXACT });
    let uca = ai(Alphabet::Unicode, Forms::Compatible);
    let win = ai(Alphabet::Windows, Forms::Final);
    for (c, two) in [("æ", "ae"), ("Æ", "AE"), ("œ", "oe"), ("ȸ", "db"), ("ʦ", "ts"), ("ꜳ", "aa"), ("ĳ", "ij"), ("ß", "ss")] {
        assert_eq!(uca.compare(c, two), Ordering::Equal, "{c} = {two}");
        let (cb, first_z) = (format!("{c}b"), format!("{}zz", &two[..1]));
        assert_eq!(uca.compare(&cb, &first_z), Ordering::Less, "{cb} < {first_z}");
    }
    for (c, two) in [("æ", "ae"), ("œ", "oe"), ("ĳ", "ij"), ("þ", "th"), ("ȸ", "db"), ("ǆ", "dz"), ("ß", "ss")] {
        assert_eq!(win.compare(c, two), Ordering::Equal, "{c} = {two}");
        let (cb, first_z) = (format!("{c}b"), format!("{}zz", &two[..1]));
        assert_eq!(win.compare(&cb, &first_z), Ordering::Less, "{cb} < {first_z}");
    }
    assert_eq!(uca.compare("œuvre", "opéra"), Ordering::Less);
    // Unicode's algorithm keeps `þ` a letter of its own, after `z`; `_general_ci` all of them.
    assert_eq!(uca.compare("þ", "th"), Ordering::Greater);
    let general = ai(Alphabet::General, Forms::Final);
    assert_eq!(general.compare("æ", "ae"), Ordering::Greater);
    assert_eq!(general.compare("æ", "z"), Ordering::Greater);
}

/// The algorithm's older versions take other letters for two: `utf8mb4_unicode_ci` (4.0.0) `œ`
/// but neither `æ` nor `ȸ`, `utf8mb4_unicode_520_ci` all three, as MySQL 8.4 and MariaDB 11
/// answer. Under the newest version's letters `utf8mb4_unicode_ci` columns sorted worse.
#[test]
fn older_versions_take_other_letters_for_two() {
    let v4 = Collate::Text(older(Alphabet::Unicode400));
    let v52 = Collate::Text(older(Alphabet::Unicode520));
    assert_eq!(v4.compare("œ", "oe"), Ordering::Equal);
    assert_ne!(v4.compare("æ", "ae"), Ordering::Equal);
    assert_ne!(v4.compare("ȸ", "db"), Ordering::Equal);
    assert_eq!(v4.compare("Straße", "strasse"), Ordering::Equal);
    for (c, two) in [("œ", "oe"), ("æ", "ae"), ("ȸ", "db")] {
        assert_eq!(v52.compare(c, two), Ordering::Equal, "{c} = {two}");
    }
}

/// Where accents count, Unicode's algorithm (`utf8mb4_0900_as_ci`) sorts `æ` after `ae` with
/// any accents and before itself with one, where SQL Server's (`Latin1_General_100_CI_AS`) still
/// takes it for `ae`, and its `ǆ` for `dž`. Where case counts too, SQL Server's `Æ` is `AE` and
/// its `ȸ` sorts after `db`.
#[test]
fn letters_taken_for_two_with_accents_and_case() {
    let ci = |alphabet, forms| Collate::Text(TextRules { case: true, trailing_spaces: true, forms, alphabet, ..TextRules::EXACT });
    let sorted = |collate: Collate, values: &[&'static str]| {
        let mut v: Vec<&'static str> = values.to_vec();
        v.sort_by(|a, b| collate.compare(a, b));
        v
    };
    let uca = ci(Alphabet::Unicode, Forms::Compatible);
    assert_eq!(sorted(uca, &["æ\u{301}", "aé", "æ", "ae", "áe", "äe", "aeb"]), ["ae", "aé", "áe", "äe", "æ", "æ\u{301}", "aeb"]);
    assert_eq!(uca.compare("ȸ", "db"), Ordering::Equal);
    let win = ci(Alphabet::Windows, Forms::Final);
    assert_eq!(win.compare("æ", "ae"), Ordering::Equal);
    assert_eq!(win.compare("æ\u{301}", "aé"), Ordering::Equal);
    assert_eq!(win.compare("ǆ", "dž"), Ordering::Equal);
    assert_eq!(win.compare("ǆ", "dz"), Ordering::Greater);
    let cs = Collate::Text(TextRules { accents: true, trailing_spaces: true, alphabet: Alphabet::Windows, ..TextRules::EXACT });
    assert_eq!(cs.compare("Æ", "AE"), Ordering::Equal);
    assert_eq!(sorted(cs, &["Æ", "Ae", "ae", "aE"]), ["ae", "aE", "Ae", "Æ"]);
    assert_eq!(cs.compare("ȸ", "db"), Ordering::Greater);
}

/// The tables are sorted (they are searched), place only what is no ASCII (ASCII keeps its order
/// and its fast path), never put a letter after itself, and take a letter for two that they do
/// not place.
#[test]
fn the_tables_are_well_formed() {
    let tables = [
        (super::uca::LETTERS, super::uca::EXPANSIONS),
        (super::uca400::LETTERS, super::uca400::EXPANSIONS),
        (super::uca520::LETTERS, super::uca520::EXPANSIONS),
        (super::windows::LETTERS, super::windows::EXPANSIONS),
        (super::general::LETTERS, super::general::EXPANSIONS),
    ];
    for (letters, expansions) in tables {
        assert!(letters.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(letters.iter().all(|&(c, anchor, _)| !c.is_ascii() && c != anchor));
        assert!(expansions.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(expansions.iter().all(|e| !e.0.is_ascii() && letters.binary_search_by_key(&e.0, |l| l.0).is_err()));
    }
    for marks in [super::marks::UCA, super::marks::WINDOWS] {
        assert!(marks.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
