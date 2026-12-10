//! Dates and durations. The status line needs very little of either, so this
//! is a few small functions rather than a date library.

/// Days since 1970-01-01 for a calendar date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The calendar date for a day number, as (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The local calendar day a timestamp falls on, as a day number. "Today's
/// spend" should roll over at the user's midnight, not at UTC's.
pub fn local_day(ts: i64) -> i64 {
    let t = ts as libc::time_t;
    // SAFETY: `tm` is a plain C struct, valid when zeroed, and both pointers
    // outlive the call.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return ts.div_euclid(86_400);
        }
        tm
    };
    days_from_civil(
        i64::from(tm.tm_year) + 1900,
        i64::from(tm.tm_mon) + 1,
        i64::from(tm.tm_mday),
    )
}

/// `2026-03-09` for a day number. Used as the key for daily spend.
pub fn day_key(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Parses an ISO 8601 timestamp such as `2026-03-09T14:30:00Z` or
/// `2026-03-09T14:30:00.250+10:00` into epoch seconds.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || !s.is_ascii() {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = &s[from..to];
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let date_ok = b[4] == b'-' && b[7] == b'-';
    let join_ok = matches!(b[10], b'T' | b't' | b' ');
    let time_ok = b[13] == b':' && b[16] == b':';
    if !(date_ok && join_ok && time_ok) {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digits: String = rest[1..].chars().filter(|c| *c != ':').collect();
            if digits.len() != 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let hh: i64 = digits[..2].parse().ok()?;
            let mm: i64 = digits[2..].parse().ok()?;
            sign * (hh * 3600 + mm * 60)
        }
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// A compact countdown: `3d11h`, `2h05m`, `42m`.
pub fn countdown(secs: i64) -> String {
    if secs <= 0 {
        return "0m".to_string();
    }
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d}d{h}h")
    } else if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{m}m")
    }
}

/// How long ago something happened, loosely: `just now`, `12 min ago`, `3h ago`.
pub fn ago(secs: i64) -> String {
    match secs {
        s if s < 90 => "just now".to_string(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 172_800 => format!("{}h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for day in [-1, 0, 59, 11_016, 11_017, 20_000, 20_453] {
            let (y, m, d) = civil_from_days(day);
            assert_eq!(days_from_civil(y, m, d), day);
        }
        assert_eq!(day_key(days_from_civil(2026, 2, 28) + 1), "2026-03-01");
        assert_eq!(day_key(days_from_civil(2028, 2, 28) + 1), "2028-02-29");
    }

    #[test]
    fn iso_timestamps() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2001-09-09T01:46:40Z"), Some(1_000_000_000));
        assert_eq!(parse_iso("2001-09-09T01:46:40.123Z"), Some(1_000_000_000));
        assert_eq!(parse_iso("2001-09-09T11:46:40+10:00"), Some(1_000_000_000));
        assert_eq!(parse_iso("2001-09-08T20:46:40-0500"), Some(1_000_000_000));
        assert_eq!(parse_iso("2001-09-09T01:46:40"), Some(1_000_000_000));
        assert_eq!(parse_iso("not a date at all, sorry"), None);
        assert_eq!(parse_iso("2001-13-09T01:46:40Z"), None);
        assert_eq!(parse_iso("2001-09-09T01:46:40+1"), None);
    }

    #[test]
    fn countdowns() {
        assert_eq!(countdown(-5), "0m");
        assert_eq!(countdown(59), "0m");
        assert_eq!(countdown(42 * 60), "42m");
        assert_eq!(countdown(2 * 3600 + 5 * 60), "2h05m");
        assert_eq!(countdown(3 * 86_400 + 11 * 3600 + 59 * 60), "3d11h");
    }
}
