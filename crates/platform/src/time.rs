//! The local time zone: how far the clock on the wall is from UTC at a given moment, for showing
//! times in local time (a chart's time axis). The offset is asked per moment, not once for now:
//! a time in summer and one in winter are shifted by their own daylight saving time.
//!
//! Also the calendar every crate counts days with (the proleptic Gregorian one, days counted
//! from 1970-01-01), kept here as the one crate they all build on, so that the date arithmetic
//! exists once.

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar, where 1 BC is year 0
/// (Howard Hinnant's `days_from_civil`). Counted in `i128`, so that every `i64` year has its
/// exact day; a month outside 1..=12 or a day the month does not have is the caller's to refuse
/// ([`days_in_month`]).
pub fn days_from_civil(year: i64, month: u8, day: u8) -> i128 {
    let (m, d) = (i128::from(month), i128::from(day));
    let y = i128::from(year) - i128::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`): year, month (1–12) and
/// day (1–31). The inverse of [`days_from_civil`].
pub fn civil_from_days(days: i128) -> (i128, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    (yoe + era * 400 + i128::from(m <= 2), m, d)
}

/// How many days `month` (1–12) of `year` has; 1 BC (year 0) is a leap year.
pub fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// The day of the Unix time `secs` in UTC, as `2026-10-01`.
pub fn utc_date(secs: u64) -> String {
    let (year, month, day) = civil_from_days(i128::from(secs / 86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

/// How many seconds local time is east of UTC at the UTC time `utc_secs` (seconds since
/// 1970-01-01T00:00:00Z): 3600 in Central Europe in winter, 7200 in summer, negative west of
/// Greenwich. None where the system does not say, or for a time it cannot convert.
pub fn offset_at(utc_secs: i64) -> Option<i64> {
    imp::offset_at(utc_secs)
}

#[cfg(unix)]
mod imp {
    pub fn offset_at(utc_secs: i64) -> Option<i64> {
        // `time_t` is 32 bits on some targets, where a time past 2038 has no offset.
        #[allow(clippy::useless_conversion)]
        let at: libc::time_t = utc_secs.try_into().ok()?;
        // SAFETY: `localtime_r` reads the time given and writes into the `tm` given, both on
        // this stack, and reads the time zone the C library loaded (from TZ or /etc/localtime).
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&at, &mut tm).is_null() {
                return None;
            }
            Some(tm.tm_gmtoff as i64)
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};

    /// Seconds from 1601-01-01, where a FILETIME counts from, to 1970-01-01.
    const EPOCH_1601: i64 = 11_644_473_600;
    /// FILETIME's units (100 ns) in a second.
    const PER_SECOND: i64 = 10_000_000;

    pub fn offset_at(utc_secs: i64) -> Option<i64> {
        let ticks = utc_secs.checked_add(EPOCH_1601)?.checked_mul(PER_SECOND)?;
        let ticks = u64::try_from(ticks).ok()?;
        let utc_ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        // SAFETY: the structures are plain data on this stack, read or written by each call;
        // a null time zone means the one the system is set to, with its daylight saving rules.
        unsafe {
            let mut utc: SYSTEMTIME = std::mem::zeroed();
            let mut local: SYSTEMTIME = std::mem::zeroed();
            let mut local_ft: FILETIME = std::mem::zeroed();
            if FileTimeToSystemTime(&utc_ft, &mut utc) == 0
                || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
                || SystemTimeToFileTime(&local, &mut local_ft) == 0
            {
                return None;
            }
            let local_ticks = (u64::from(local_ft.dwHighDateTime) << 32 | u64::from(local_ft.dwLowDateTime)) as i64;
            Some((local_ticks - ticks as i64) / PER_SECOND)
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub fn offset_at(_utc_secs: i64) -> Option<i64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_dates_are_inverses() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1, 1, 1), -719_162);
        assert_eq!(days_from_civil(1900, 1, 1), -25_567);
        assert_eq!(days_from_civil(2000, 3, 1) - days_from_civil(2000, 2, 28), 2, "2000 is a leap year");
        assert_eq!(days_from_civil(1900, 3, 1) - days_from_civil(1900, 2, 28), 1, "1900 is not");
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(days_from_civil(0, 2, 29)), (0, 2, 29), "1 BC is a leap year");
        for days in (-1_000_000..1_000_000).step_by(997) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y as i64, m, d), days);
            assert!(d <= days_in_month(y as i64, m));
        }
        let far = i64::MAX / 2;
        assert_eq!(civil_from_days(days_from_civil(far, 12, 31)), (i128::from(far), 12, 31));
    }

    #[test]
    fn months_have_their_lengths() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2023, 2), 28);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(0, 2), 29);
        assert_eq!(days_in_month(2024, 4), 30);
        assert_eq!(days_in_month(2024, 12), 31);
    }

    #[test]
    fn utc_dates_are_written_as_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400), "2000-02-29");
        assert_eq!(utc_date(4_107_542_399), "2100-02-28");
        assert_eq!(utc_date(1_790_812_799), "2026-09-30");
    }

    /// The offset is a whole number of minutes within a day of UTC, wherever the test runs,
    /// in winter and in summer.
    #[test]
    fn the_offset_is_within_a_day() {
        // 2026-01-15 and 2026-07-15, noon UTC.
        for at in [1_768_478_400, 1_784_116_800] {
            if let Some(off) = super::offset_at(at) {
                assert!(off.abs() <= 14 * 3600 && off % 60 == 0, "{off}");
            }
        }
    }

    /// Times in winter and in summer get their own offsets: the test runs itself again in a
    /// zone with daylight saving time (Central Europe, written as a rule so no zone files are
    /// needed), since the zone is read once per process.
    #[cfg(unix)]
    #[test]
    fn summer_and_winter_have_their_own_offsets() {
        if std::env::var_os("KVERO_TIME_CHILD").is_some() {
            assert_eq!(super::offset_at(1_768_478_400), Some(3600), "January");
            assert_eq!(super::offset_at(1_784_116_800), Some(7200), "July");
            // 2026-03-29 00:59:59 UTC is the last second of winter time, 01:00 the first of summer.
            assert_eq!(super::offset_at(1_774_745_999), Some(3600));
            assert_eq!(super::offset_at(1_774_746_000), Some(7200));
            return;
        }
        let me = std::env::current_exe().unwrap();
        let out = std::process::Command::new(me)
            .args(["--exact", "time::tests::summer_and_winter_have_their_own_offsets", "--test-threads=1"])
            .env("KVERO_TIME_CHILD", "1")
            .env("TZ", "CET-1CEST,M3.5.0,M10.5.0/3")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "the child ran no test");
    }
}
