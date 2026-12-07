//! Numbers written as text, read exactly: the one grammar of decimal text in core.

use std::borrow::Cow;
use std::cmp::Ordering;

/// A decimal number read from its text: `12.5`, `-0.001`, `+7`, `.5`, `5.`, and with an
/// exponent, `1.25e1` or `1.0E-05`. It is read exactly: its digits stay the text they are, never a
/// float that rounds them, so decimals compare by their exact value ([`Ord`]) however many digits
/// they have.
///
/// It also keeps whether its text has an exponent, and whether the text as sent is JSON's
/// spelling of the number, for the writers that keep a number's text as sent where their
/// grammar has it and write its plain spelling ([`Decimal::canonical`]) where it does not.
#[derive(Clone, Copy, Debug)]
pub struct Decimal<'a> {
    /// The text it was read from, without the white space around it.
    text: &'a str,
    negative: bool,
    /// The integer digits without leading zeros, and the fraction digits without trailing
    /// zeros: both empty for zero.
    int: &'a str,
    frac: &'a str,
    /// The power of ten the digits are scaled by: the exponent, held at ±2^40 (see
    /// [`Decimal::parse`]).
    exp: i64,
    /// It is written with an exponent.
    exponent: bool,
    /// The text as sent, white space around it included, is a JSON number.
    json: bool,
}

/// An exponent beyond what any text could balance is held here, so that sums of it stay in range.
const EXPONENT_LIMIT: i64 = 1 << 40;

impl<'a> Decimal<'a> {
    /// Reads a decimal, with or without an exponent; white space around it is skipped, and
    /// nothing else is: `NaN`, `$5.00`, `1,5`, `1e`, `.` and `1 e5` are none.
    ///
    /// An exponent beyond what any text could balance is held at ±2^40, so that sums of it stay
    /// in range: `1e99999999999999999999` still compares above `1e400`.
    pub fn parse(s: &'a str) -> Option<Decimal<'a>> {
        let text = s.trim();
        let (mantissa, exp, exponent) = match text.find(['e', 'E']) {
            None => (text, 0, false),
            Some(at) => {
                let written = &text[at + 1..];
                let digits = written.strip_prefix(['-', '+']).unwrap_or(written);
                if !is_digits(digits) {
                    return None;
                }
                let n = digits.parse::<i64>().map_or(EXPONENT_LIMIT, |n| n.min(EXPONENT_LIMIT));
                (&text[..at], if written.starts_with('-') { -n } else { n }, true)
            }
        };
        let (negative, plus, digits) = match mantissa.as_bytes().first() {
            Some(b'-') => (true, false, &mantissa[1..]),
            Some(b'+') => (false, true, &mantissa[1..]),
            _ => (false, false, mantissa),
        };
        let (int, frac, point) = match digits.split_once('.') {
            Some((int, frac)) => (int, frac, true),
            None => (digits, "", false),
        };
        let valid = !(int.is_empty() && frac.is_empty()) && int.bytes().all(|b| b.is_ascii_digit()) && frac.bytes().all(|b| b.is_ascii_digit());
        if !valid {
            return None;
        }
        // JSON's grammar: no white space around it and no plus sign, an optional minus, then `0`
        // or digits that do not start with one, and digits after a point. Its exponent is any
        // exponent this reads.
        let padded = text.len() != s.len();
        let json = !padded && !plus && !int.is_empty() && (int.len() == 1 || !int.starts_with('0')) && !(point && frac.is_empty());
        let (int, frac) = (int.trim_start_matches('0'), frac.trim_end_matches('0'));
        let zero = int.is_empty() && frac.is_empty();
        Some(Decimal { text, negative: negative && !zero, int, frac, exp, exponent, json })
    }

    /// [`Decimal::parse`] for a plain decimal: one written without an exponent.
    pub fn parse_plain(s: &'a str) -> Option<Decimal<'a>> {
        Decimal::parse(s).filter(Decimal::is_plain)
    }

    /// A whole number as a decimal, its text written into `buf`, to compare it with decimals
    /// exactly.
    pub(super) fn of_int(i: i64, buf: &'a mut [u8; 20]) -> Decimal<'a> {
        let mut n = i.unsigned_abs();
        let mut at = buf.len();
        while n > 0 {
            at -= 1;
            buf[at] = b'0' + (n % 10) as u8;
            n /= 10;
        }
        let digits = at;
        if at == buf.len() {
            at -= 1;
            buf[at] = b'0';
        } else if i < 0 {
            at -= 1;
            buf[at] = b'-';
        }
        let buf: &'a [u8; 20] = buf;
        let text = std::str::from_utf8(&buf[at..]).unwrap_or("");
        let int = std::str::from_utf8(&buf[digits..]).unwrap_or("");
        Decimal { text, negative: i < 0, int, frac: "", exp: 0, exponent: false, json: true }
    }

    /// The text it was read from, without the white space around it.
    pub fn text(&self) -> &'a str {
        self.text
    }

    /// Whether it is written without an exponent: `12.5`, not `1.25e1`.
    pub fn is_plain(&self) -> bool {
        !self.exponent
    }

    /// Whether the text it was read from is a JSON number as sent: no white space around it or
    /// plus sign, no leading zero (`0.5`, not `00.5` or `.5`), and digits after a point (`5` or
    /// `5.0`, not `5.`). The JSON writer keeps such a text, and writes any other in its plain
    /// spelling ([`Decimal::canonical`]).
    pub fn is_json(&self) -> bool {
        self.json
    }

    /// Its significant digits, from the first that is not zero to the last that is not zero: 3
    /// for `0.00123`, `12300` and `1.23e9`, none for zero. The zeros that end a whole number are
    /// its scale, not digits.
    pub fn significant_digits(&self) -> usize {
        self.significand().map_or(0, |(_, int, frac)| int.len() + frac.len())
    }

    /// The number as an `i64`, when it is a whole number in its range: `-42.000` and `1e3` are,
    /// `12.5` and `9223372036854775808` are not.
    pub fn to_i64(&self) -> Option<i64> {
        let Some((place, int, frac)) = self.significand() else { return Some(0) };
        let digits = (int.len() + frac.len()) as i64;
        // A fraction is left, or it is at least 10^19, beyond any i64.
        if place < digits || place > 19 {
            return None;
        }
        let mut n = int.bytes().chain(frac.bytes()).fold(0i128, |n, b| n * 10 + i128::from(b - b'0'));
        for _ in digits..place {
            n *= 10;
        }
        i64::try_from(if self.negative { -n } else { n }).ok()
    }

    /// Its plain text: no plus sign, leading zeros or trailing fraction zeros, and `0` for zero
    /// (`+012.50` is `12.5`, `-0.0` is `0`), so that equal plain decimals are equal texts. One
    /// written with an exponent keeps its exponent as written after its plain digits (`+.50e3`
    /// is `0.5e3`): written out, an exponent such as `1e99999999999999999999` would not fit in
    /// memory. Every dialect's SQL and JSON read this text as the number.
    pub fn canonical(&self) -> Cow<'a, str> {
        let exponent = self.text.find(['e', 'E']).map_or("", |at| &self.text[at..]);
        let mut out = String::with_capacity(self.int.len() + self.frac.len() + exponent.len() + 3);
        if self.negative {
            out.push('-');
        }
        out.push_str(if self.int.is_empty() { "0" } else { self.int });
        if !self.frac.is_empty() {
            out.push('.');
            out.push_str(self.frac);
        }
        out.push_str(exponent);
        if out == self.text { Cow::Borrowed(self.text) } else { Cow::Owned(out) }
    }

    /// A number that is not zero as the place of its first digit (1 for `1.5`, 0 for `0.5`, -1
    /// for `0.05`) and its digits from the first to the last that is not zero, in two pieces.
    /// None for zero.
    fn significand(&self) -> Option<(i64, &'a str, &'a str)> {
        let (int, frac) = (self.int, self.frac);
        if !int.is_empty() {
            // `int` has no leading zeros; its trailing ones count only when a fraction follows.
            let int_digits = if frac.is_empty() { int.trim_end_matches('0') } else { int };
            return Some((int.len() as i64 + self.exp, int_digits, frac));
        }
        // `frac` has no trailing zeros, so it is empty only for zero.
        let digits = frac.trim_start_matches('0');
        (!digits.is_empty()).then(|| (self.exp - (frac.len() - digits.len()) as i64, "", digits))
    }
}

/// Whether `s` is one or more ASCII digits.
fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// By exact value: the sign, then the place of the first digit, then the digits from there.
impl Ord for Decimal<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => return Ordering::Greater,
            (true, false) => return Ordering::Less,
            _ => {}
        }
        let magnitude = match (self.significand(), other.significand()) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some((x, xi, xf)), Some((y, yi, yf))) => x.cmp(&y).then_with(|| xi.bytes().chain(xf.bytes()).cmp(yi.bytes().chain(yf.bytes()))),
        };
        if self.negative { magnitude.reverse() } else { magnitude }
    }
}

impl PartialOrd for Decimal<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Equal by value: `1.0` equals `1` and `1e0`.
impl PartialEq for Decimal<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Decimal<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    /// What each text reads as: its sign, digits and exponent, and how it is written.
    #[test]
    fn decimals_read_as_written() {
        /// Sign, integer digits, fraction digits, exponent.
        type Parts = (bool, &'static str, &'static str, i64);
        // text, its parts, and whether it is plain and JSON's spelling as sent
        let cases: &[(&str, Parts, [bool; 2])] = &[
            ("12.50", (false, "12", "5", 0), [true, true]),
            ("-0.001", (true, "", "001", 0), [true, true]),
            ("+007", (false, "7", "", 0), [true, false]),
            ("+7", (false, "7", "", 0), [true, false]),
            ("007", (false, "7", "", 0), [true, false]),
            ("0", (false, "", "", 0), [true, true]),
            ("-0.0", (false, "", "", 0), [true, true]),
            (".5", (false, "", "5", 0), [true, false]),
            ("5.", (false, "5", "", 0), [true, false]),
            (" 7 ", (false, "7", "", 0), [true, false]),
            ("1.0e-05", (false, "1", "", -5), [false, true]),
            ("1.5E+2", (false, "1", "5", 2), [false, true]),
            ("-0e5", (false, "", "", 5), [false, true]),
            ("+1e5", (false, "1", "", 5), [false, false]),
            (".5e3", (false, "", "5", 3), [false, false]),
            ("1e99999999999999999999", (false, "1", "", EXPONENT_LIMIT), [false, true]),
            ("1e-99999999999999999999", (false, "1", "", -EXPONENT_LIMIT), [false, true]),
        ];
        for &(s, parts, written) in cases {
            let d = Decimal::parse(s).unwrap_or_else(|| panic!("{s} is a decimal"));
            assert_eq!((d.negative, d.int, d.frac, d.exp), parts, "{s}");
            assert_eq!([d.is_plain(), d.is_json()], written, "{s}");
            assert_eq!(d.text(), s.trim(), "{s}");
            assert_eq!(Decimal::parse_plain(s).is_some(), written[0], "{s}");
        }
        for s in [
            "", " ", ".", "-", "+", "-.", "e5", ".e5", "1e", "1e+", "1e5.3", "1.5.3", "--1", "+-1", "1 e5", "1 .5", "- 5", "1,5", "$5.00", "NaN", "inf",
            "-Infinity", "0x10", "1_0", "\u{661}",
        ] {
            assert!(Decimal::parse(s).is_none(), "{s:?} is no decimal");
        }
    }

    /// The digits a number needs, its plain text, and the whole number it may be.
    #[test]
    fn significant_digits_canonical_text_and_integers() {
        for (s, digits, canonical, int) in [
            ("0.00123", 3, "0.00123", None),
            ("12300", 3, "12300", Some(12300)),
            ("1.23e9", 3, "1.23e9", Some(1_230_000_000)),
            ("+012.50", 3, "12.5", None),
            ("-42.000", 2, "-42", Some(-42)),
            ("-0.0", 0, "0", Some(0)),
            (".5", 1, "0.5", None),
            ("1e3", 1, "1e3", Some(1000)),
            ("1e-3", 1, "1e-3", None),
            ("9223372036854775807", 19, "9223372036854775807", Some(i64::MAX)),
            ("-9223372036854775808", 19, "-9223372036854775808", Some(i64::MIN)),
            ("9223372036854775808", 19, "9223372036854775808", None),
            ("10000000000000000000", 1, "10000000000000000000", None),
            ("1e99999999999999999999", 1, "1e99999999999999999999", None),
            // An exponent stays as written, after the plain digits.
            ("1.0e-05", 1, "1e-05", None),
            ("+1.50E+3", 2, "1.5E+3", Some(1500)),
            (".5e3", 1, "0.5e3", Some(500)),
            ("-007.e2", 1, "-7e2", Some(-700)),
            ("-0.0e5", 0, "0e5", Some(0)),
        ] {
            let d = Decimal::parse(s).unwrap();
            assert_eq!((d.significant_digits(), d.canonical().as_ref(), d.to_i64()), (digits, canonical, int), "{s}");
        }
        let mut buf = [0u8; 20];
        for i in [0, 7, -7, i64::MAX, i64::MIN] {
            let d = Decimal::of_int(i, &mut buf);
            assert_eq!((d.text().to_string(), d.to_i64()), (i.to_string(), Some(i)));
        }
    }

    /// Decimals compare by exact value, whatever their spelling.
    #[test]
    fn decimals_order_by_exact_value() {
        use Ordering::*;
        let d = |s: &'static str| Decimal::parse(s).unwrap();
        for (a, b, want) in [
            ("1", "1.0", Equal),
            ("-0", "0", Equal),
            ("0.00001", "1.0e-05", Equal),
            ("1e3", "1000", Equal),
            ("0.1", "0.10000000000000000001", Less),
            ("-5", "-40", Greater),
            ("1e-400", "0", Greater),
            ("1e99999999999999999999", "1e400", Greater),
        ] {
            assert_eq!(d(a).cmp(&d(b)), want, "{a} vs {b}");
        }
        let mut buf = [0u8; 20];
        assert_eq!(Decimal::of_int(-40, &mut buf).cmp(&d("-5")), Less);
        assert_eq!(Decimal::of_int(0, &mut buf).cmp(&d("-0.0")), Equal);
    }
}
