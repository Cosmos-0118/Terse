//! Calendar maths for the history and block-log pages. The shell supplies the current UTC
//! offset, so no time-zone database is needed.

const DAY: i64 = 86_400;

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September",
    "October", "November", "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
];

/// Local day number (days since 1970-01-01) of the Unix time `ts`.
pub fn local_day(ts: u64, offset: i64) -> i64 {
    (ts as i64 + offset).div_euclid(DAY)
}

fn secs_of_day(ts: u64, offset: i64) -> i64 {
    (ts as i64 + offset).rem_euclid(DAY)
}

/// "10:41 PM".
pub fn clock12(ts: u64, offset: i64) -> String {
    let s = secs_of_day(ts, offset);
    let (h, m) = (s / 3600, s % 3600 / 60);
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    format!("{h12}:{m:02} {}", if h < 12 { "AM" } else { "PM" })
}

/// "22:41:31".
pub fn clock24(ts: u64, offset: i64) -> String {
    let s = secs_of_day(ts, offset);
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

/// (year, month 1..=12, day 1..=31) of a local day number.
fn civil(day: i64) -> (i64, usize, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m as usize, d)
}

fn weekday(day: i64) -> usize {
    (day + 4).rem_euclid(7) as usize // 1970-01-01 was a Thursday
}

/// "Nov 29, 2026".
pub fn short_date(day: i64) -> String {
    let (y, m, d) = civil(day);
    format!("{} {d}, {y}", &MONTHS[m - 1][..3])
}

/// "Sunday, November 29, 2026".
pub fn long_date(day: i64) -> String {
    let (y, m, d) = civil(day);
    format!("{}, {} {d}, {y}", WEEKDAYS[weekday(day)], MONTHS[m - 1])
}

/// "Today - Sunday, November 29, 2026", "Yesterday - ...", or just the long date.
pub fn day_heading(day: i64, today: i64) -> String {
    match today - day {
        0 => format!("Today - {}", long_date(day)),
        1 => format!("Yesterday - {}", long_date(day)),
        _ => long_date(day),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        // 2026-11-29 22:41:31 UTC.
        let ts = 1_795_992_091;
        assert_eq!(local_day(ts, 0), 20_786);
        assert_eq!(long_date(20_786), "Sunday, November 29, 2026");
        assert_eq!(short_date(20_786), "Nov 29, 2026");
        assert_eq!(clock24(ts, 0), "22:41:31");
        assert_eq!(clock12(ts, 0), "10:41 PM");
        assert_eq!(day_heading(20_786, 20_786), "Today - Sunday, November 29, 2026");
        assert_eq!(long_date(0), "Thursday, January 1, 1970");
    }

    #[test]
    fn offset_moves_the_day() {
        let ts = 1_795_992_091; // 22:41 UTC
        assert_eq!(local_day(ts, 3 * 3600), 20_787);
        assert_eq!(clock12(ts, 3 * 3600), "1:41 AM");
        assert_eq!(clock12(0, 0), "12:00 AM");
    }
}
