//! `money` as plain numeric text. The server writes `money` for its `lc_monetary`
//! (`-$1,234.50`, `-1.234,50 €`, `($1,234.50)`); the driver stores it as the number it is
//! (`-1234.50`), exact, so that it sorts and exports as a number. A text whose decimals cannot be
//! told for sure stays the server's.

/// The parts of a `money` text: what stands before and after the amount (currency symbol and
/// sign), and the amount's runs of digits with the separators between them (`1`, `234`, `50`
/// and `,`, `.` in `-$1,234.50`).
struct MoneyText<'a> {
    before: &'a str,
    after: &'a str,
    runs: Vec<&'a str>,
    seps: Vec<&'a str>,
}

impl<'a> MoneyText<'a> {
    fn split(text: &'a str) -> Option<MoneyText<'a>> {
        let start = text.find(|c: char| c.is_ascii_digit())?;
        let end = text.rfind(|c: char| c.is_ascii_digit())? + 1;
        let (mut runs, mut seps) = (Vec::new(), Vec::new());
        let mut rest = &text[start..end];
        while !rest.is_empty() {
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            runs.push(&rest[..digits]);
            rest = &rest[digits..];
            if !rest.is_empty() {
                let sep = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
                seps.push(&rest[..sep]);
                rest = &rest[sep..];
            }
        }
        Some(MoneyText { before: &text[..start], after: &text[end..], runs, seps })
    }

    /// Whether the text stands for a negative amount: the negative sign is a minus or the
    /// parentheses around the amount; the positive sign of the locales in use is empty or a plus.
    fn negative(&self) -> bool {
        self.before.chars().chain(self.after.chars()).any(|c| matches!(c, '-' | '(' | '\u{2212}'))
    }

    /// All digits of the amount, which is the int8 of the smallest unit.
    fn digits(&self) -> String {
        self.runs.concat()
    }
}

/// The most decimals of a locale: PostgreSQL takes `frac_digits` beyond it for none given, and
/// writes two.
const MAX_DECIMALS: usize = 10;

/// The most digits of an amount, which is an int8 of the smallest unit.
const MAX_DIGITS: usize = 19;

/// The longest sample a format is learnt from, in bytes: many times what a locale's currency
/// symbol, sign and separators around 17 digits take.
const MAX_SAMPLE: usize = 200;

/// Whether `runs` with `seps` between them are an amount the server writes without decimals:
/// no leading zero, and the same separator after every group of one to six digits from the
/// right (PostgreSQL uses the first group size of `mon_grouping`, three if it has none).
fn grouped(runs: &[&str], seps: &[&str]) -> bool {
    let Some((first, rest)) = runs.split_first() else { return false };
    if rest.is_empty() {
        return first.len() == 1 || !first.starts_with('0');
    }
    let group = rest[0].len();
    (1..=6).contains(&group)
        && rest.iter().all(|r| r.len() == group)
        && (1..=group).contains(&first.len())
        && !first.starts_with('0')
        && seps.iter().all(|s| *s == seps[0])
}

/// How the session's `lc_monetary` writes `money`, learnt from a known amount (see
/// `PgSession::load_settings`): the decimals, the decimal point, the thousands separator and the
/// size of the groups, and the text around a positive and a negative amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MoneyFormat {
    digits: usize,
    point: String,
    sep: String,
    group: usize,
    plus: (String, String),
    minus: (String, String),
}

impl MoneyFormat {
    /// The format that writes 1234567 whole units as `positive` and minus that as `negative`,
    /// or None when these texts do not have the shape the server gives money. The texts are what
    /// the other side sent, so their size and number of decimals are checked before anything is
    /// written by them.
    pub(super) fn learn(positive: &str, negative: &str) -> Option<MoneyFormat> {
        if positive.len() > MAX_SAMPLE || negative.len() > MAX_SAMPLE {
            return None;
        }
        let p = MoneyText::split(positive)?;
        let n = MoneyText::split(negative)?;
        let digits = p.digits().len().checked_sub(7).filter(|&d| d <= MAX_DECIMALS)?;
        // The runs of the whole units, and the thousands separators between them.
        let whole = p.runs.len().checked_sub(usize::from(digits > 0)).filter(|&w| w > 1)?;
        let point = if digits > 0 { p.seps.last()?.to_string() } else { ".".to_string() };
        let format = MoneyFormat {
            digits,
            point,
            sep: p.seps.first()?.to_string(),
            group: p.runs[whole - 1].len(),
            plus: (p.before.to_string(), p.after.to_string()),
            minus: (n.before.to_string(), n.after.to_string()),
        };
        let units = format!("1234567{}", "0".repeat(digits));
        (format.write(&units, false) == positive && format.write(&units, true) == negative).then_some(format)
    }

    /// The text the server writes in this format for the amount whose smallest units are
    /// `units`, as PostgreSQL's `cash_out` does: every digit, with at least one before the
    /// decimal point.
    fn write(&self, units: &str, negative: bool) -> String {
        let units = units.trim_start_matches('0');
        let all = format!("{units:0>width$}", width = self.digits + 1);
        let (whole, decimals) = all.split_at(all.len() - self.digits);
        let (before, after) = if negative { &self.minus } else { &self.plus };
        let mut out = before.clone();
        for (i, d) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % self.group == 0 {
                out.push_str(&self.sep);
            }
            out.push(d);
        }
        if self.digits > 0 {
            out.push_str(&self.point);
            out.push_str(decimals);
        }
        out.push_str(after);
        out
    }

    /// Whether `text` is what this format writes for the amount in it.
    pub(super) fn wrote(&self, text: &str) -> bool {
        let Some(t) = MoneyText::split(text) else { return false };
        let units = t.digits();
        units.len() <= MAX_DIGITS && self.write(&units, t.negative()) == text
    }
}

/// A `money` value as plain numeric text (`-1234.50`), exact, from the text the server writes
/// for it: `-$1,234.50`, `-1.234,50 €`, `($1,234.50)` or `¥1,235`. The server writes every digit
/// of the amount (an int8 of the smallest unit) with the sign and currency symbol around it,
/// groups of digits separated, and exactly as many digits after the decimal point as the locale
/// has decimals.
///
/// The decimals come from the text itself, as `lc_monetary` can change in the middle of a
/// statement (`SELECT set_config('lc_monetary', …), v FROM t`) without the session seeing it.
/// The last separator is the decimal point, or, when the locale has no decimals, a thousands
/// separator: only one of the two readings fits the grouping of most texts. A text that fits
/// both, such as `1.234` (1.234 with three decimals or 1234 with none), is a number only when it
/// is exactly what `known`, the session's locale as last asked, writes for it. None, so that the
/// value stays the server's text, when the decimals cannot be told for sure.
pub(super) fn money_number(text: &str, known: Option<&MoneyFormat>) -> Option<String> {
    let t = MoneyText::split(text)?;
    let last = t.runs.last()?.len();
    let with_point = !t.seps.is_empty() && last <= MAX_DECIMALS && grouped(&t.runs[..t.runs.len() - 1], &t.seps[..t.seps.len() - 1]);
    let without = grouped(&t.runs, &t.seps);
    let digits = match (with_point, without) {
        (true, false) => last,
        (false, true) => 0,
        (true, true) => known.filter(|f| (f.digits == last || f.digits == 0) && f.wrote(text))?.digits,
        (false, false) => return None,
    };
    let all = t.digits();
    let (whole, decimals) = all.split_at(all.len() - digits);
    let whole = whole.trim_start_matches('0');
    let mut out = String::with_capacity(all.len() + 3);
    if t.negative() {
        out.push('-');
    }
    out.push_str(if whole.is_empty() { "0" } else { whole });
    if digits > 0 {
        out.push('.');
        out.push_str(decimals);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B38: money as the server writes it for various `lc_monetary` locales, as plain numbers,
    /// whatever locale the session is known to have.
    #[test]
    fn money_reads_as_a_plain_number() {
        let cases: &[(&str, &str)] = &[
            ("$1,234.50", "1234.50"),
            ("-$1,234.50", "-1234.50"),
            ("($1,234.50)", "-1234.50"),
            ("$0.05", "0.05"),
            ("-$0.05", "-0.05"),
            ("$999.00", "999.00"),
            ("-1.234,50 €", "-1234.50"),
            ("1\u{202f}234,50\u{a0}€", "1234.50"),
            ("Fr. 1'234.50", "1234.50"),
            ("Fr.-1'234.50", "-1234.50"),
            ("1,234.567 KWD", "1234.567"),
            ("د.ك. 0.005-", "-0.005"),
            ("¥1,234,567,8901", "1234567.8901"),
            ("¥12", "12"),
            ("￥-5", "-5"),
            ("₩0", "0"),
            ("$92,233,720,368,547,758.07", "92233720368547758.07"),
            ("-$92,233,720,368,547,758.08", "-92233720368547758.08"),
            ("-92.233.720.368.547.758.08 €", "-92233720368547758.08"),
        ];
        let us = MoneyFormat::learn("$1,234,567.00", "-$1,234,567.00").unwrap();
        let jp = MoneyFormat::learn("￥1,234,567", "￥-1,234,567").unwrap();
        for known in [None, Some(&us), Some(&jp)] {
            for (text, want) in cases {
                assert_eq!(money_number(text, known).as_deref(), Some(*want), "{text} with {known:?}");
            }
            // No amount at all, or no grouping the server writes: left as text.
            for text in ["money", "", "$0,50.5", "$12,345,67.00", "$01,234", "$1,234.5.00"] {
                assert_eq!(money_number(text, known), None, "{text} with {known:?}");
            }
        }
    }

    /// R7: the decimals of a text that fits both readings, a decimal point or a thousands
    /// separator, come from the session's known locale, and only when that locale writes the
    /// value exactly so; otherwise it stays the server's text.
    #[test]
    fn money_that_fits_two_decimals_needs_the_known_locale() {
        let kw = MoneyFormat::learn("د.ك. 1,234,567.000", "د.ك. 1,234,567.000-").unwrap();
        let jp = MoneyFormat::learn("￥1,234,567", "￥-1,234,567").unwrap();
        let cl = MoneyFormat::learn("$1.234.567", "-$1.234.567").unwrap();
        assert_eq!((kw.digits, kw.point.as_str(), kw.sep.as_str(), kw.group), (3, ".", ",", 3));
        assert_eq!((jp.digits, jp.sep.as_str(), jp.group), (0, ",", 3));
        assert_eq!(kw.write("5", true), "د.ك. 0.005-");
        assert_eq!(kw.write("0", false), "د.ك. 0.000");
        assert_eq!(jp.write("1234567890", true), "￥-1,234,567,890");
        let cases: &[(&str, Option<&MoneyFormat>, Option<&str>)] = &[
            ("د.ك. 1.234", Some(&kw), Some("1.234")),
            ("د.ك. 1.234", Some(&jp), None),
            ("د.ك. 1.234", None, None),
            ("￥1,234", Some(&jp), Some("1234")),
            ("￥-1,234,567", Some(&jp), Some("-1234567")),
            // Groups all alike would also be a locale whose point is its separator.
            ("￥1,234,567,890", Some(&jp), Some("1234567890")),
            ("￥1,234,567,890", None, None),
            ("￥1,234", Some(&kw), None),
            ("￥1,234,567", Some(&kw), None),
            ("￥1,234,567", None, None),
            // The same symbol and a thousands separator where the known locale has its point.
            ("$1.234", Some(&cl), Some("1234")),
            ("$1.234", Some(&kw), None),
        ];
        for (text, known, want) in cases {
            assert_eq!(money_number(text, *known).as_deref(), *want, "{text} with {known:?}");
        }
        assert!(kw.wrote("د.ك. 1,234.567") && !kw.wrote("￥1,234,567") && !jp.wrote("د.ك. 1.234"));
        assert_eq!(MoneyFormat::learn("$1234567.00", "-$1234567.00"), None, "no grouping to learn");
        assert_eq!(MoneyFormat::learn("money", "money"), None);
        assert_eq!(MoneyFormat::learn("$123456700", "-$123456700"), None);
    }

    /// A sample no PostgreSQL writes teaches nothing, however many decimals it has or however
    /// long its symbol and separators are, and an amount of more digits than an int8 has is none
    /// of the format's. Ten decimals, the most a locale has, are learnt.
    #[test]
    fn samples_no_locale_writes_teach_nothing() {
        let sample = |decimals: usize| format!("$1,234,567.{}", "0".repeat(decimals));
        let learn = |s: &str| MoneyFormat::learn(s, &format!("-{s}"));
        assert_eq!(learn(&sample(10)).map(|f| f.digits), Some(10));
        for decimals in [11, 100, 65_535, 70_000] {
            assert_eq!(learn(&sample(decimals)), None, "{decimals} decimals");
        }
        let long = "x".repeat(100_000);
        assert_eq!(learn(&format!("{long}1,234,567.00")), None);
        assert_eq!(learn(&format!("$1{long}234{long}567.00")), None);
        let us = learn(&sample(2)).unwrap();
        assert!(us.wrote("$92,233,720,368,547,758.07"));
        let many = format!("$123{}.00", ",456".repeat(30_000));
        assert!(!us.wrote(&many));
    }
}
