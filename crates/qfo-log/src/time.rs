//! Clock times for log lines, without a date-time crate.

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's
/// `civil_from_days`).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Local seconds since 1970 for a UTC time in milliseconds.
fn local_secs(utc_ms: i64, offset: fn(i64) -> i64) -> i64 {
    let s = utc_ms.div_euclid(1000);
    s + offset(s)
}

/// "14:02:11" in local time.
pub fn clock(utc_ms: i64, offset: fn(i64) -> i64) -> String {
    let s = local_secs(utc_ms, offset).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// "2026-12-15" in local time.
pub fn date(utc_ms: i64, offset: fn(i64) -> i64) -> String {
    let (y, m, d) = civil_from_days(local_secs(utc_ms, offset).div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Milliseconds since 1970 now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(_: i64) -> i64 {
        0
    }
    fn plus_one_hour(_: i64) -> i64 {
        3600
    }

    #[test]
    fn clock_and_date() {
        // 2026-12-15 14:02:11 UTC
        let ms = 1_781_532_131_000;
        assert_eq!(date(ms, utc), "2026-06-15");
        let ms = 1_797_343_331_000;
        assert_eq!(date(ms, utc), "2026-12-15");
        assert_eq!(clock(ms, utc), "14:02:11");
        assert_eq!(clock(ms, plus_one_hour), "15:02:11");
        assert_eq!(date(0, utc), "1970-01-01");
        assert_eq!(clock(-1000, utc), "23:59:59");
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }
}
