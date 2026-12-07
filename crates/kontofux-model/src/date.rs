/* date.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Calendar dates. A `Date` is always a real day of the proleptic Gregorian
// calendar within `Date::MIN..=Date::MAX`: its fields are private, the only
// constructors check them, and decoding (database, IPC) checks them again.
// Every input path (CAMT, MT940/FinTS data from the bank helper, the
// dialogs) therefore goes through `Date::new`, and nothing downstream
// (fingerprints, grouping by month, balance history, sorting) ever sees
// month 13 or 30 February.
//
// Just enough calendar arithmetic for the app (day numbers, weekdays,
// Monday-aligned weeks) lives here too, rather than pulling in a date/time
// crate.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A calendar date between [`Date::MIN`] and [`Date::MAX`]. See the module
/// documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "DateParts", into = "DateParts")]
pub struct Date {
    // Field order matters: the derived ordering is chronological.
    year: i32,
    month: u32,
    day: u32,
}

/// The encoded shape of a [`Date`] (unchanged from when its fields were
/// public), checked by `TryFrom` when decoded.
#[derive(Serialize, Deserialize)]
#[serde(rename = "Date")]
struct DateParts {
    year: i32,
    month: u32,
    day: u32,
}

impl From<Date> for DateParts {
    fn from(date: Date) -> Self {
        DateParts { year: date.year, month: date.month, day: date.day }
    }
}

impl TryFrom<DateParts> for Date {
    type Error = InvalidDate;

    fn try_from(parts: DateParts) -> Result<Self, Self::Error> {
        Date::new(parts.year, parts.month, parts.day).ok_or(InvalidDate)
    }
}

/// A year, month and day that are no [`Date`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidDate;

impl fmt::Display for InvalidDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a valid date")
    }
}

impl std::error::Error for InvalidDate {}

/// Why typed text is not a date (see [`Date::parse_input`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateInputError {
    /// Not written as `YYYY-MM-DD` or `DD.MM.YYYY`.
    Format,
    /// Written correctly, but no such day exists (e.g. 30 February, or
    /// month 13).
    NoSuchDay,
    /// A real day, but outside [`Date::MIN`]..=[`Date::MAX`].
    OutOfRange,
}

impl fmt::Display for DateInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DateInputError::Format => "not written as YYYY-MM-DD or DD.MM.YYYY",
            DateInputError::NoSuchDay => "no such day",
            DateInputError::OutOfRange => "year out of range",
        })
    }
}

impl std::error::Error for DateInputError {}

impl Date {
    /// The earliest date: nothing a bank, a statement or a user enters
    /// for this app lies before it.
    pub const MIN: Date = Date { year: 1900, month: 1, day: 1 };
    /// The latest date: years have four digits, so the ISO form is always
    /// `YYYY-MM-DD`.
    pub const MAX: Date = Date { year: 9999, month: 12, day: 31 };

    /// The date, if `day` exists in that month and the date lies within
    /// [`Date::MIN`]..=[`Date::MAX`].
    pub const fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        if year < Date::MIN.year || year > Date::MAX.year {
            return None;
        }
        match days_in_month(year, month) {
            Some(days) if day >= 1 && day <= days => Some(Date { year, month, day }),
            _ => None,
        }
    }

    pub const fn year(self) -> i32 {
        self.year
    }

    /// 1 (January) to 12.
    pub const fn month(self) -> u32 {
        self.month
    }

    /// 1 to 31.
    pub const fn day(self) -> u32 {
        self.day
    }

    /// The date `days` days later (earlier for negative `days`), clamped to
    /// [`Date::MIN`]..=[`Date::MAX`].
    pub fn add_days(self, days: i64) -> Date {
        Date::from_day_number(self.day_number().saturating_add(days))
    }

    /// How many days `later` is after `self` (negative if it is before).
    pub fn days_until(self, later: Date) -> i64 {
        later.day_number() - self.day_number()
    }

    /// The ISO weekday: 1 for Monday to 7 for Sunday.
    pub fn weekday(self) -> u32 {
        // 1970-01-01 (day 0) was a Thursday.
        (self.day_number() + 3).rem_euclid(7) as u32 + 1
    }

    /// How many days this date's month has (28 to 31).
    pub fn days_in_month(self) -> u32 {
        // The month is valid, so this is always `Some`.
        days_in_month(self.year, self.month).unwrap_or(31)
    }

    /// Whether this is a Saturday or a Sunday.
    pub fn is_weekend(self) -> bool {
        self.weekday() >= 6
    }

    /// Whether SEPA payments are settled on this day: not a weekend and
    /// not a TARGET2 closing day (1 January, Good Friday, Easter Monday,
    /// 1 May, 25 and 26 December). An order due on another day is carried
    /// out on the next business day.
    pub fn is_sepa_business_day(self) -> bool {
        if self.is_weekend() {
            return false;
        }
        let easter = easter_sunday(self.year);
        let moving_holiday = easter.is_some_and(|easter| {
            let offset = easter.days_until(self);
            offset == -2 || offset == 1
        });
        let fixed_holiday = matches!((self.month, self.day), (1, 1) | (5, 1) | (12, 25) | (12, 26));
        !moving_holiday && !fixed_holiday
    }

    /// Reads exactly `YYYY-MM-DD` (ASCII digits, as ISO 8601 and XML
    /// Schema `xs:date` write a date).
    pub fn parse_iso(text: &str) -> Option<Date> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let year = digits(text.get(0..4)?)?;
        let month = digits(text.get(5..7)?)?;
        let day = digits(text.get(8..10)?)?;
        Date::new(i32::try_from(year).ok()?, month, day)
    }

    /// Reads a date typed by the user: `YYYY-MM-DD` or the German
    /// `DD.MM.YYYY` (day and month may have one digit). Both are
    /// unambiguous, unlike `DD/MM/YYYY` vs. `MM/DD/YYYY`, so both are always
    /// accepted, whatever the language. Surrounding white space is ignored.
    pub fn parse_input(text: &str) -> Result<Date, DateInputError> {
        let text = text.trim();
        let (year, month, day) = if let Some((year, month, day)) = split_three(text, '-') {
            (year, month, day)
        } else if let Some((day, month, year)) = split_three(text, '.') {
            (year, month, day)
        } else {
            return Err(DateInputError::Format);
        };
        let (Some(year), Some(month), Some(day)) =
            ((year.len() == 4).then(|| digits(year)).flatten(), month_or_day(month), month_or_day(day))
        else {
            return Err(DateInputError::Format);
        };
        // Four digits always fit.
        let year = year as i32;
        if days_in_month(year, month).is_none_or(|days| !(1..=days).contains(&day)) {
            return Err(DateInputError::NoSuchDay);
        }
        Date::new(year, month, day).ok_or(DateInputError::OutOfRange)
    }

    /// Days since 1970-01-01 (negative before it).
    pub fn day_number(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// The date of a day number (see [`Self::day_number`]), clamped to
    /// [`Date::MIN`]..=[`Date::MAX`].
    pub fn from_day_number(days: i64) -> Date {
        let days = days.clamp(Date::MIN.day_number(), Date::MAX.day_number());
        let (year, month, day) = civil_from_days(days);
        Date { year, month, day }
    }

    /// The Monday that starts the (Monday-aligned) week containing this
    /// date. Doesn't implement ISO 8601 week *numbering* (which has its own
    /// year-boundary rules), only a stable, chronological grouping into
    /// 7-day buckets, which is all chart bucketing needs. Clamped to
    /// [`Date::MIN`].
    pub fn week_start(self) -> Date {
        self.add_days(-i64::from(self.weekday() - 1))
    }
}

/// `YYYY-MM-DD`.
impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The number of days of `month` in `year`, or `None` for a month outside
/// 1..=12.
const fn days_in_month(year: i32, month: u32) -> Option<u32> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 if leap => Some(29),
        2 => Some(28),
        _ => None,
    }
}

/// Easter Sunday of `year` in the Gregorian calendar (the anonymous
/// Gregorian algorithm, "Meeus/Jones/Butcher"); `None` outside the years a
/// [`Date`] covers.
fn easter_sunday(year: i32) -> Option<Date> {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    Date::new(year, u32::try_from(month).ok()?, u32::try_from(day).ok()?)
}

/// Splits `text` at exactly two `separator`s.
fn split_three(text: &str, separator: char) -> Option<(&str, &str, &str)> {
    let mut parts = text.split(separator);
    let parts3 = (parts.next()?, parts.next()?, parts.next()?);
    parts.next().is_none().then_some(parts3)
}

/// A month or day of one or two digits.
fn month_or_day(text: &str) -> Option<u32> {
    (1..=2).contains(&text.len()).then(|| digits(text)).flatten()
}

/// A non-empty run of ASCII digits (no sign, no white space).
fn digits(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Days since 1970-01-01, for any proleptic-Gregorian date (dates before
/// 1970 come back negative). Howard Hinnant's `days_from_civil` algorithm,
/// see <http://howardhinnant.github.io/date_algorithms.html#days_from_civil>.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { i64::from(year) - 1 } else { i64::from(year) };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (i64::from(month) + 9) % 12; // [0, 11], Mar=0 .. Feb=11
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };
    (year as i32, month, day)
}

/// Seconds since the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Timestamp(pub i64);

impl Timestamp {
    /// The current system time. Clamped to the epoch for clocks set
    /// before 1970, which only happens on badly misconfigured systems.
    pub fn now() -> Self {
        let seconds =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
        Timestamp(i64::try_from(seconds).unwrap_or(i64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn only_real_days_within_the_range_are_dates() {
        assert!(Date::new(2024, 2, 29).is_some());
        assert!(Date::new(2000, 2, 29).is_some());
        assert!(Date::new(2026, 12, 31).is_some());
        for (year, month, day) in [
            (2026, 2, 29),
            (1900, 2, 29),
            (2026, 2, 30),
            (2026, 4, 31),
            (2026, 13, 1),
            (2026, 0, 1),
            (2026, 1, 0),
            (2026, 1, 32),
            (1899, 12, 31),
            (10_000, 1, 1),
            (-1, 1, 1),
            (i32::MAX, 1, 1),
        ] {
            assert_eq!(Date::new(year, month, day), None, "{year}-{month}-{day}");
        }
        assert_eq!(Date::new(1900, 1, 1), Some(Date::MIN));
        assert_eq!(Date::new(9999, 12, 31), Some(Date::MAX));
    }

    #[test]
    fn invalid_dates_are_refused_when_decoded() {
        let encoded = postcard::to_stdvec(&d(2026, 5, 1)).unwrap();
        assert_eq!(postcard::from_bytes::<Date>(&encoded).unwrap(), d(2026, 5, 1));
        // The encoding is the plain (year, month, day) struct.
        assert_eq!(encoded, postcard::to_stdvec(&DateParts { year: 2026, month: 5, day: 1 }).unwrap());

        for (year, month, day) in [(2026, 2, 30), (2026, 13, 1), (2026, 0, 0), (999_999, 1, 1)] {
            let bad = postcard::to_stdvec(&DateParts { year, month, day }).unwrap();
            assert!(postcard::from_bytes::<Date>(&bad).is_err(), "{year}-{month}-{day}");
        }
    }

    #[test]
    fn iso_dates_are_read_exactly() {
        assert_eq!(Date::parse_iso("2026-05-01"), Some(d(2026, 5, 1)));
        for bad in ["2026-5-01", "2026-05-1", "26-05-01", "2026-02-30", "2026-13-01", "+026-05-01", "2026/05/01", ""] {
            assert_eq!(Date::parse_iso(bad), None, "{bad}");
        }
        assert_eq!(d(2026, 5, 1).to_string(), "2026-05-01");
        assert_eq!(Date::MIN.to_string(), "1900-01-01");
    }

    #[test]
    fn typed_dates_accept_iso_and_the_german_form() {
        assert_eq!(Date::parse_input("2026-05-01"), Ok(d(2026, 5, 1)));
        assert_eq!(Date::parse_input(" 2026-5-1 "), Ok(d(2026, 5, 1)));
        assert_eq!(Date::parse_input("01.05.2026"), Ok(d(2026, 5, 1)));
        assert_eq!(Date::parse_input("1.5.2026"), Ok(d(2026, 5, 1)));
        assert_eq!(Date::parse_input("29.02.2024"), Ok(d(2024, 2, 29)));
    }

    #[test]
    fn typed_dates_report_why_they_are_refused() {
        for malformed in
            ["", "not a date", "2026/05/01", "05/01/2026", "1.5.26", "20226-05-01", "2026-05-01-", "1.5.2026."]
        {
            assert_eq!(Date::parse_input(malformed), Err(DateInputError::Format), "{malformed}");
        }
        for impossible in ["2026-02-30", "31.04.2026", "29.02.2026", "2026-13-01", "00.01.2026"] {
            assert_eq!(Date::parse_input(impossible), Err(DateInputError::NoSuchDay), "{impossible}");
        }
        for far in ["1850-05-01", "01.01.0999"] {
            assert_eq!(Date::parse_input(far), Err(DateInputError::OutOfRange), "{far}");
        }
        assert_eq!(Date::parse_input("1850-02-30"), Err(DateInputError::NoSuchDay));
    }

    #[test]
    fn day_numbers_match_known_reference_points_and_round_trip() {
        assert_eq!(d(1970, 1, 1).day_number(), 0);
        assert_eq!(d(1969, 12, 31).day_number(), -1);
        assert_eq!(d(2000, 3, 1).day_number(), 11_017);
        assert_eq!(d(2026, 5, 1).day_number(), 20_574);
        for year in [1900, 1969, 1970, 1971, 2000, 2026, 2100, 9999] {
            for month in 1..=12u32 {
                for day in [1u32, 15, 28] {
                    let date = d(year, month, day);
                    assert_eq!(Date::from_day_number(date.day_number()), date);
                }
            }
        }
    }

    #[test]
    fn arithmetic_crosses_months_years_and_leap_days_and_stays_in_range() {
        assert_eq!(d(2026, 3, 1).add_days(-1), d(2026, 2, 28));
        assert_eq!(d(2024, 2, 28).add_days(1), d(2024, 2, 29));
        assert_eq!(d(2026, 12, 31).add_days(1), d(2027, 1, 1));
        assert_eq!(d(2026, 5, 20).add_days(-89), d(2026, 2, 20));
        assert_eq!(d(2026, 2, 20).days_until(d(2026, 5, 20)), 89);
        assert_eq!(d(2026, 5, 20).days_until(d(2026, 2, 20)), -89);
        assert_eq!(Date::MAX.add_days(1), Date::MAX);
        assert_eq!(Date::MIN.add_days(i64::MIN), Date::MIN);
        assert_eq!(d(2026, 1, 1).add_days(i64::MAX), Date::MAX);
    }

    #[test]
    fn easter_follows_the_gregorian_computus() {
        assert_eq!(easter_sunday(2024), Some(d(2024, 3, 31)));
        assert_eq!(easter_sunday(2026), Some(d(2026, 4, 5)));
        assert_eq!(easter_sunday(2038), Some(d(2038, 4, 25)), "latest possible date");
        assert_eq!(easter_sunday(2285), Some(d(2285, 3, 22)), "earliest possible date");
        assert_eq!(easter_sunday(1900), Some(d(1900, 4, 15)));
    }

    #[test]
    fn sepa_business_days_skip_weekends_and_target_closing_days() {
        // 2026: Good Friday 3 April, Easter Monday 6 April.
        for closed in
            [d(2026, 1, 1), d(2026, 4, 3), d(2026, 4, 6), d(2026, 5, 1), d(2026, 12, 25), d(2026, 5, 9), d(2026, 5, 10)]
        {
            assert!(!closed.is_sepa_business_day(), "{closed}");
        }
        // 26 December 2026 is a Saturday; 2025's is a Friday.
        assert!(!d(2025, 12, 26).is_sepa_business_day());
        for open in [d(2026, 4, 2), d(2026, 4, 7), d(2026, 12, 24), d(2026, 12, 31), d(2026, 10, 2), d(2026, 5, 8)] {
            assert!(open.is_sepa_business_day(), "{open}");
        }
    }

    #[test]
    fn weekdays_and_week_starts() {
        // 2026-05-04 is a Monday, 2026-05-10 a Sunday.
        assert_eq!(d(2026, 5, 4).weekday(), 1);
        assert_eq!(d(2026, 5, 10).weekday(), 7);
        assert!(d(2026, 5, 9).is_weekend() && !d(2026, 5, 8).is_weekend());
        assert_eq!(d(2026, 5, 4).week_start(), d(2026, 5, 4));
        assert_eq!(d(2026, 5, 8).week_start(), d(2026, 5, 4));
        assert_eq!(d(2026, 5, 31).week_start(), d(2026, 5, 25));
        assert_eq!(d(2026, 6, 1).week_start(), d(2026, 6, 1));
        // 1900-01-01 was a Monday, so no week is clamped.
        assert_eq!(Date::MIN.weekday(), 1);
    }

    #[test]
    fn months_have_their_lengths() {
        assert_eq!(d(2026, 2, 10).days_in_month(), 28);
        assert_eq!(d(2024, 2, 10).days_in_month(), 29);
        assert_eq!(d(2026, 4, 1).days_in_month(), 30);
        assert_eq!(d(2026, 12, 31).days_in_month(), 31);
    }
}
