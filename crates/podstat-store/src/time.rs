// SPDX-License-Identifier: 0BSD
//! Pure UTC civil calendar math, bucket timestamp flooring, and SQLite date parsing.

use crate::error::StoreError;

const SECONDS_PER_FIVE_MIN: i64 = 300;
const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: i64 = 86_400;

/// Converts `u64` to SQLite `i64` with saturation at `i64::MAX`.
#[inline]
pub(crate) fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Converts SQLite `i64` to `u64`, clamping negative values to zero.
#[inline]
pub(crate) fn i64_to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// Returns days since `1970-01-01` for a proleptic Gregorian UTC date.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = adjusted_year.div_euclid(400);
    let yoe = adjusted_year.rem_euclid(400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Converts days since `1970-01-01` to `(year, month, day)` in UTC.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u32, day as u32)
}

/// Floors a Unix timestamp in seconds to its 5-minute UTC bucket.
#[inline]
pub fn floor_5m(ts_s: i64) -> i64 {
    ts_s.div_euclid(SECONDS_PER_FIVE_MIN) * SECONDS_PER_FIVE_MIN
}

/// Floors a Unix timestamp in seconds to its 1-hour UTC bucket.
#[inline]
pub fn floor_hour(ts_s: i64) -> i64 {
    ts_s.div_euclid(SECONDS_PER_HOUR) * SECONDS_PER_HOUR
}

/// Floors a Unix timestamp in seconds to `00:00:00` UTC of its day.
#[inline]
pub fn floor_day(ts_s: i64) -> i64 {
    ts_s.div_euclid(SECONDS_PER_DAY) * SECONDS_PER_DAY
}

/// Floors a Unix timestamp in seconds to `YYYY-MM-01 00:00:00` UTC.
pub fn floor_month(ts_s: i64) -> i64 {
    let (year, month, _) = civil_from_days(ts_s.div_euclid(SECONDS_PER_DAY));
    days_from_civil(year, month, 1) * SECONDS_PER_DAY
}

/// Floors a Unix timestamp in seconds to `YYYY-01-01 00:00:00` UTC.
pub fn floor_year(ts_s: i64) -> i64 {
    let (year, _, _) = civil_from_days(ts_s.div_euclid(SECONDS_PER_DAY));
    days_from_civil(year, 1, 1) * SECONDS_PER_DAY
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Parses a SQLite UTC date string into Unix epoch seconds.
///
/// Accepts `YYYY-MM-DD HH:MM:SS`, `YYYY-MM-DDTHH:MM:SS`, `YYYY-MM-DD`,
/// `YYYY-MM`, and `YYYY` with optional trailing `Z` or fractional seconds.
pub fn parse_sqlite_datetime(raw: &str) -> Result<i64, StoreError> {
    let trimmed = raw.trim().trim_end_matches('Z');
    if trimmed.is_empty() {
        return Err(StoreError::InvalidData("empty sqlite datetime".into()));
    }
    let (date_part, time_part) = match trimmed.split_once([' ', 'T']) {
        Some((date, time)) => (date, Some(time)),
        None => (trimmed, None),
    };

    let mut date_fields = date_part.split('-');
    let year: i64 = date_fields
        .next()
        .ok_or_else(|| StoreError::InvalidData(format!("missing year in {raw}")))?
        .parse()
        .map_err(|_| StoreError::InvalidData(format!("invalid year in {raw}")))?;
    let month: u32 = match date_fields.next() {
        Some(part) => part.parse().map_err(|_| StoreError::InvalidData(format!("invalid month in {raw}")))?,
        None => 1,
    };
    let day: u32 = match date_fields.next() {
        Some(part) => part.parse().map_err(|_| StoreError::InvalidData(format!("invalid day in {raw}")))?,
        None => 1,
    };
    if date_fields.next().is_some() {
        return Err(StoreError::InvalidData(format!("extra date fields in {raw}")));
    }

    let max_day = days_in_month(year, month);
    if !(1..=12).contains(&month) || day == 0 || day > max_day {
        return Err(StoreError::InvalidData(format!("date out of range in {raw}")));
    }

    let (hour, minute, second) = match time_part {
        None => (0_i64, 0_i64, 0_i64),
        Some(time_str) => parse_hms(time_str, raw)?,
    };

    let days = days_from_civil(year, month, day);
    Ok(days * SECONDS_PER_DAY + hour * SECONDS_PER_HOUR + minute * 60 + second)
}

fn parse_hms(time_str: &str, raw: &str) -> Result<(i64, i64, i64), StoreError> {
    let core = time_str.split('.').next().unwrap_or(time_str);
    let mut parts = core.split(':');
    let hour: i64 = parts
        .next()
        .ok_or_else(|| StoreError::InvalidData(format!("missing hour in {raw}")))?
        .parse()
        .map_err(|_| StoreError::InvalidData(format!("invalid hour in {raw}")))?;
    let minute: i64 = parts
        .next()
        .ok_or_else(|| StoreError::InvalidData(format!("missing minute in {raw}")))?
        .parse()
        .map_err(|_| StoreError::InvalidData(format!("invalid minute in {raw}")))?;
    let second: i64 = match parts.next() {
        Some(part) => part.parse().map_err(|_| StoreError::InvalidData(format!("invalid second in {raw}")))?,
        None => 0,
    };
    if parts.next().is_some() || !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=59).contains(&second)
    {
        return Err(StoreError::InvalidData(format!("time out of range in {raw}")));
    }
    Ok((hour, minute, second))
}
