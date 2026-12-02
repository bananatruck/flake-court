//! Sample flaky test, flaky for one known reason: the calendar.
//!
//! The test computes tomorrow's date by adding one to the day of the month and
//! checks that the result is a real date. That holds on most days and fails on
//! the last day of every month.

use std::time::{SystemTime, UNIX_EPOCH};

/// Civil date (year, month, day) in UTC from days since 1970-01-01, after
/// Howard Hinnant's days_from_civil inverse.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn main() {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before 1970")
        .as_secs() as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    // The bug: tomorrow is "the same month, one day later".
    let tomorrow = (y, m, d + 1);
    assert!(
        tomorrow.2 <= days_in_month(y, m),
        "today is {y}-{m:02}-{d:02}, and 'tomorrow' {y}-{m:02}-{:02} is not a date",
        tomorrow.2
    );
    println!("ok: today is {y}-{m:02}-{d:02}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(24_855), (2038, 1, 19));
    }
}
