/* money.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Exact amounts and calendar days: amounts are whole minor units (cents)
//! of a currency, never floating point; days are checked calendar dates.

use std::cmp::Ordering;
use std::fmt;

use crate::types::{Date, Money};

/// How many digits a currency's minor unit has (ISO 4217): 2 for most, 0
/// for e.g. JPY, 3 for e.g. KWD.
pub fn minor_digits(currency: &str) -> u32 {
    const NONE: &[&str] = &[
        "BIF", "CLP", "DJF", "GNF", "ISK", "JPY", "KMF", "KRW", "PYG", "RWF", "UGX", "UYI", "VND", "VUV", "XAF", "XOF",
        "XPF",
    ];
    const THREE: &[&str] = &["BHD", "IQD", "JOD", "KWD", "LYD", "OMR", "TND"];
    if NONE.contains(&currency) {
        0
    } else if THREE.contains(&currency) {
        3
    } else {
        2
    }
}

/// How a decimal amount is written: its decimal separator, and the
/// separator between groups of thousands, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Separators {
    pub decimal: char,
    pub grouping: Option<char>,
}

impl Separators {
    /// `1,234.56`
    pub const POINT: Separators = Separators { decimal: '.', grouping: Some(',') };
    /// `1.234,56`
    pub const COMMA: Separators = Separators { decimal: ',', grouping: Some('.') };
}

impl Money {
    /// `minor_units` of `currency` (ISO 4217, e.g. `EUR`).
    pub fn new(minor_units: i64, currency: &str) -> Self {
        Money { minor_units, currency: currency.to_owned() }
    }

    /// The amount `text` says, exactly: an optional sign (`-`, `+` or
    /// `−`), digits (grouped as `separators` say, or not at all), and at
    /// most as many decimals as `currency` has (more only if they are
    /// zeros). Spaces around are ignored. `None` if it is anything else or
    /// too large.
    pub fn parse(text: &str, currency: &str, separators: Separators) -> Option<Money> {
        let text = text.trim();
        let (negative, digits) = match text.chars().next()? {
            '-' | '−' => (true, &text[text.chars().next()?.len_utf8()..]),
            '+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (whole, fraction) = match digits.split_once(separators.decimal) {
            Some((whole, fraction)) => (whole, fraction),
            None => (digits, ""),
        };
        let whole: String = match separators.grouping {
            Some(grouping) if whole.contains(grouping) => {
                let groups: Vec<&str> = whole.split(grouping).collect();
                let well_grouped =
                    groups[0].len() <= 3 && !groups[0].is_empty() && groups[1..].iter().all(|group| group.len() == 3);
                if !well_grouped {
                    return None;
                }
                groups.concat()
            }
            _ => whole.to_owned(),
        };
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let places = minor_digits(currency) as usize;
        let (kept, rest) = fraction.split_at(fraction.len().min(places));
        if rest.bytes().any(|b| b != b'0') {
            return None;
        }
        let mut minor: i64 = 0;
        for digit in whole.bytes().chain(kept.bytes()).chain(std::iter::repeat_n(b'0', places - kept.len())) {
            minor = minor.checked_mul(10)?.checked_add(i64::from(digit - b'0'))?;
        }
        Some(Money::new(if negative { -minor } else { minor }, currency))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let places = minor_digits(&self.currency);
        let sign = if self.minor_units < 0 { "-" } else { "" };
        let units = self.minor_units.unsigned_abs();
        if places == 0 {
            return write!(f, "{sign}{units} {}", self.currency);
        }
        let scale = 10u64.pow(places);
        write!(f, "{sign}{}.{:0width$} {}", units / scale, units % scale, self.currency, width = places as usize)
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's
/// algorithm).
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted + 2) / 5 + 1) as u32;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

impl Date {
    /// The day, if it exists (years 1 to 9999).
    pub fn new(year: i32, month: u8, day: u8) -> Option<Date> {
        let valid = (1..=9999).contains(&year) && (1..=days_in_month(year, month)).contains(&day);
        valid.then_some(Date { year, month, day })
    }

    /// A day written `YYYY-MM-DD`, alone or at the start of a timestamp
    /// (`2026-12-19T10:00:00Z`).
    pub fn parse_iso(text: &str) -> Option<Date> {
        let text = text.trim();
        let (day, rest) = text.split_at_checked(10)?;
        if !(rest.is_empty() || rest.starts_with(['T', ' '])) {
            return None;
        }
        let bytes = day.as_bytes();
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        Self::from_parts(&day[0..4], &day[5..7], &day[8..10])
    }

    /// A day written day, month and year with `separator` between them
    /// (`19.12.2026`, `19/12/2026`), with a four-digit year.
    pub fn parse_dmy(text: &str, separator: char) -> Option<Date> {
        let mut parts = text.trim().split(separator);
        let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some()
            || year.len() != 4
            || day.is_empty()
            || day.len() > 2
            || month.is_empty()
            || month.len() > 2
        {
            return None;
        }
        Self::from_parts(year, month, day)
    }

    fn from_parts(year: &str, month: &str, day: &str) -> Option<Date> {
        let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
        if !digits(year) || !digits(month) || !digits(day) {
            return None;
        }
        Date::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
    }

    /// The day `days` later (earlier, if negative); `None` outside the
    /// years 1 to 9999.
    pub fn add_days(&self, days: i64) -> Option<Date> {
        let (year, month, day) = civil_from_days(
            days_from_civil(i64::from(self.year), u32::from(self.month), u32::from(self.day)).checked_add(days)?,
        );
        Date::new(i32::try_from(year).ok()?, month as u8, day as u8)
    }

    fn key(&self) -> (i32, u8, u8) {
        (self.year, self.month, self.day)
    }
}

impl PartialOrd for Date {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Date {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eur(text: &str, separators: Separators) -> Option<i64> {
        Money::parse(text, "EUR", separators).map(|money| money.minor_units)
    }

    #[test]
    fn amounts_are_read_exactly() {
        assert_eq!(eur("1.234,56", Separators::COMMA), Some(123_456));
        assert_eq!(eur("-1.234,5", Separators::COMMA), Some(-123_450));
        assert_eq!(eur("−0,99", Separators::COMMA), Some(-99));
        assert_eq!(eur(" 12 ", Separators::COMMA), Some(1200));
        assert_eq!(eur("1,234.56", Separators::POINT), Some(123_456));
        assert_eq!(eur("+1234.560", Separators::POINT), Some(123_456));
        assert_eq!(Money::parse("1,234", "JPY", Separators::POINT).map(|m| m.minor_units), Some(1234));
        assert_eq!(Money::parse("1.234", "KWD", Separators::POINT).map(|m| m.minor_units), Some(1234));
        for bad in ["", "-", "1.234.5", "12,34,56", "1,23.45", "1.2345", "12a", "1e3", "--1", "92233720368547758.08"] {
            assert_eq!(eur(bad, Separators::POINT), None, "{bad}");
        }
        assert_eq!(eur("1.234,567", Separators::COMMA), None, "more decimals than the currency has");
    }

    #[test]
    fn amounts_are_shown_with_their_currency_s_decimals() {
        assert_eq!(Money::new(-123_456, "EUR").to_string(), "-1234.56 EUR");
        assert_eq!(Money::new(5, "EUR").to_string(), "0.05 EUR");
        assert_eq!(Money::new(1234, "JPY").to_string(), "1234 JPY");
        assert_eq!(Money::new(1234, "KWD").to_string(), "1.234 KWD");
    }

    #[test]
    fn days_are_checked_read_and_counted() {
        assert!(Date::new(2024, 2, 29).is_some());
        assert!(Date::new(2026, 2, 29).is_none());
        assert!(Date::new(2026, 13, 1).is_none());
        assert!(Date::new(0, 1, 1).is_none());
        assert_eq!(Date::parse_iso("2026-12-19"), Date::new(2026, 12, 19));
        assert_eq!(Date::parse_iso("2026-12-19T10:00:00Z"), Date::new(2026, 12, 19));
        assert_eq!(Date::parse_iso("2026-12-19x"), None);
        assert_eq!(Date::parse_iso("2026/12/19"), None);
        assert_eq!(Date::parse_iso("2026-1-19"), None);
        assert_eq!(Date::parse_iso("2026-02-30"), None);
        assert_eq!(Date::parse_dmy("19.12.2026", '.'), Date::new(2026, 12, 19));
        assert_eq!(Date::parse_dmy("1/2/2026", '/'), Date::new(2026, 2, 1));
        assert_eq!(Date::parse_dmy("19.12.26", '.'), None);
        assert_eq!(Date::parse_dmy("+1.12.2026", '.'), None);
        let day = Date::new(2026, 12, 19).unwrap();
        assert_eq!(day.add_days(13), Date::new(2027, 1, 1));
        assert_eq!(day.add_days(-365), Date::new(2025, 12, 19));
        assert_eq!(Date::new(2024, 3, 1).unwrap().add_days(-1), Date::new(2024, 2, 29));
        assert_eq!(Date::new(9999, 12, 31).unwrap().add_days(1), None);
        assert!(Date::new(2026, 1, 31) < Date::new(2026, 2, 1));
        assert_eq!(day.to_string(), "2026-12-19");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }
}
