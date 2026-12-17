//! Shared UTC clock helpers backed by `jiff`.

const MS_PER_DAY: i64 = 86_400_000;

/// Current UTC Unix timestamp in milliseconds.
pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Current UTC Unix timestamp in whole seconds.
pub fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Current UTC calendar date formatted as `YYYY-MM-DD`.
pub fn utc_today() -> String {
    utc_day(now_ms())
}

/// UTC calendar date (`YYYY-MM-DD`) for a Unix timestamp in milliseconds.
pub fn utc_day(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .unwrap_or_else(|_| jiff::Timestamp::now())
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

/// Unix timestamp in milliseconds of the next UTC midnight strictly after `ms`.
pub fn next_utc_midnight_ms(ms: i64) -> i64 {
    (ms.div_euclid(MS_PER_DAY) + 1) * MS_PER_DAY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_day_and_next_midnight() {
        assert_eq!(utc_day(0), "1970-01-01");
        assert_eq!(next_utc_midnight_ms(0), MS_PER_DAY);
        assert_eq!(next_utc_midnight_ms(MS_PER_DAY - 1), MS_PER_DAY);
        assert_eq!(next_utc_midnight_ms(MS_PER_DAY), 2 * MS_PER_DAY);
    }
}
