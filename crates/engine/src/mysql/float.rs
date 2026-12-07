//! Floating-point values of the binary protocol, written as the servers' text protocol writes
//! them (`my_fcvt` and `my_gcvt`), so that a statement of the client's, which runs prepared,
//! shows the same text as the user's own.

/// The `decimals` of a column whose number of decimals is not fixed (`DECIMAL_NOT_SPECIFIED`).
const DECIMALS_NOT_FIXED: u8 = 31;

/// The significant digits of `e`, a number formatted as `{:e}` (`1.2345e17`), without trailing
/// zeros, and the place of the point counted from the left of them: `0.d1d2… × 10^point`.
fn digits_of(e: &str) -> (String, i32) {
    let (mantissa, exp) = e.split_once('e').unwrap_or((e, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = match digits.trim_end_matches('0') {
        "" => "0",
        d => d,
    };
    (digits.to_string(), exp.parse::<i32>().unwrap_or(0) + 1)
}

/// The shortest digits that read back as `v` (positive and finite), as the servers' `dtoa`
/// finds them, and the place of their point (see [`digits_of`]). Where two strings of that
/// length read back as `v`, the one nearer to it wins, and of two as near the even one:
/// Rust's shortest form takes the upper one of a tie (`186.60757446289063` for
/// 186.607574462890625, where the servers write `…062`), so the digits are rounded again from
/// the exact value, which rounds ties to even, and taken when they read back as `v` too.
fn shortest_digits(v: f64) -> (String, i32) {
    let (digits, point) = digits_of(&format!("{v:e}"));
    if digits.len() > 1 {
        let again = format!("{:.*e}", digits.len() - 1, v);
        if again.parse::<f64>() == Ok(v) {
            return digits_of(&again);
        }
    }
    (digits, point)
}

/// `v` (positive or zero, and finite) with exactly `d` decimals, as `my_fcvt` writes it (`dtoa`
/// mode 5). When the shortest digits that read back as `v` need no more than `d` decimals, they
/// are padded with zeros: `-487.925` in a `double(255,30)` is `-487.925000…`, not its binary
/// expansion `-487.925000000000011368…`, and `1.2345678901234568e17` with 3 decimals is
/// `123456789012345680.000`. Otherwise the exact value is rounded to `d` decimals, ties to even:
/// `0.03 / 32`, which is 0.00093749999…, is `0.000937`, although its shortest digits
/// `0.0009375` would round up.
fn fixed_text(v: f64, d: usize) -> String {
    let (digits, point) = shortest_digits(v);
    let len = digits.len() as i32;
    if v == 0.0 || len - point > d as i32 {
        return format!("{v:.d$}");
    }
    let mut out = String::new();
    if point <= 0 {
        out.push('0');
    } else if point < len {
        out.push_str(&digits[..point as usize]);
    } else {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (point - len) as usize));
    }
    if d > 0 {
        let mut decimals = String::with_capacity(d);
        if point < 0 {
            decimals.extend(std::iter::repeat_n('0', (-point) as usize));
        }
        if point < len {
            decimals.push_str(&digits[point.max(0) as usize..]);
        }
        decimals.extend(std::iter::repeat_n('0', d - decimals.len()));
        out.push('.');
        out.push_str(&decimals);
    }
    out
}

/// A DOUBLE (or a FLOAT, `float`) as the server's text protocol writes it, which is MySQL's and
/// MariaDB's `my_fcvt` and `my_gcvt`. A column with fixed `decimals` (`double(10,2)`) has exactly
/// that many. Otherwise the digits are the shortest that read back as the value, for a FLOAT
/// rounded to 6 significant ones, in plain notation (`0.0000001`, `100000000000000`) unless that
/// would need more than 14 zeros after the point or more than 15 digits before it
/// (`1.5e-16`, `1e15`, `1.2345678901234568e17`). MariaDB writes minus zero as `0`, MySQL as `-0`.
pub(super) fn float_text(v: f64, float: bool, decimals: u8, mariadb: bool) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    let v = if mariadb && v == 0.0 { 0.0 } else { v };
    let sign = if v.is_sign_negative() { "-" } else { "" };
    if decimals < DECIMALS_NOT_FIXED {
        return format!("{sign}{}", fixed_text(v.abs(), usize::from(decimals)));
    }
    let (digits, point) = if float { digits_of(&format!("{:.5e}", v.abs())) } else { shortest_digits(v.abs()) };
    let digits = digits.as_str();
    let len = digits.len() as i32;
    let mut out = String::from(sign);
    if v == 0.0 {
        out.push('0');
    } else if point >= -14 && (point <= 15 || len > point) {
        if point <= 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-point) as usize));
            out.push_str(digits);
        } else if point < len {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
        } else {
            out.push_str(digits);
            out.extend(std::iter::repeat_n('0', (point - len) as usize));
        }
    } else {
        out.push_str(&digits[..1]);
        if len > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push_str(&(point - 1).to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R16 and R17: fixed decimals are the shortest digits padded with zeros where those fit, and
    /// of two shortest digit strings the even one. The expected texts are what MySQL 8.4 and
    /// MariaDB 11 sent over the text protocol (`double(255,30)`, `double(30,5)`, `d / 32` of a
    /// `double(10,2)`, MariaDB's `ROUND(d, 3)`).
    #[test]
    // 186.607574462890625 is the report's value, written out exactly as the double it is.
    #[allow(clippy::excessive_precision)]
    fn fixed_and_halfway_doubles_as_the_servers_write_them() {
        let cases: &[(f64, u8, &str)] = &[
            (-487.925, 30, "-487.925000000000000000000000000000"),
            (-487.925, 5, "-487.92500"),
            (2.675, 30, "2.675000000000000000000000000000"),
            (0.000015, 30, "0.000015000000000000000000000000"),
            (1.005, 30, "1.005000000000000000000000000000"),
            (1.2345678901234568e17, 3, "123456789012345680.000"),
            (1e15, 3, "1000000000000000.000"),
            (0.1, 3, "0.100"),
            (0.0, 3, "0.000"),
            // Their shortest digits need more decimals: the exact value is rounded.
            (0.01 / 32.0, 6, "0.000313"),
            (0.03 / 32.0, 6, "0.000937"),
            (0.05 / 32.0, 6, "0.001563"),
            (0.03 / 64.0, 6, "0.000469"),
            (0.13 / 64.0, 6, "0.002031"),
            (-487.93 / 3.0, 6, "-162.643333"),
            (2.67 / 3.0, 6, "0.890000"),
            (0.125, 2, "0.12"),
            (2.675, 2, "2.67"),
            // Not fixed: of two shortest strings, the nearer one, and of two as near, the even one.
            (186.607574462890625, 31, "186.60757446289062"),
            (-487.925 / 3.0, 31, "-162.64166666666668"),
            (1.005 / 3.0, 31, "0.33499999999999996"),
            (1e15 / 3.0, 31, "333333333333333.3"),
            (f64::from(1e15f32) * 2.0, 31, "1.999999973982208e15"),
        ];
        for (v, decimals, want) in cases {
            assert_eq!(float_text(*v, false, *decimals, false), *want, "{v:e} with {decimals} decimals");
            assert_eq!(float_text(*v, false, *decimals, true), *want, "{v:e} with {decimals} decimals on MariaDB");
        }
    }
}
