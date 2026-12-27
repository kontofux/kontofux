/* numeric.rs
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

// A date in numbers, written and read in a `DateStyle`: pure functions of
// the style, so that nothing here depends on what the user chose. Which
// style applies is `super`'s.

use std::borrow::Cow;

use kontofux_core::{Date, DateStyle};

use super::format_long_date;

/// Why typed text is not a date (see [`crate::dates::parse`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateInputError {
    /// Not written in a form that is read, or in one that could mean two
    /// days.
    Format,
    /// Written correctly, but no such day exists (e.g. 30 February).
    NoSuchDay,
    /// A real day, but outside [`Date::MIN`]..=[`Date::MAX`].
    OutOfRange,
}

/// The order of the three numbers of a date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    DayMonthYear,
    MonthDayYear,
    YearMonthDay,
}

fn order(style: DateStyle) -> Order {
    match style {
        DateStyle::DayMonthYearDots | DateStyle::DayMonthYearSlashes | DateStyle::DayMonthYearDashes => {
            Order::DayMonthYear
        }
        DateStyle::MonthDayYear => Order::MonthDayYear,
        DateStyle::YearMonthDay => Order::YearMonthDay,
    }
}

fn separator(style: DateStyle) -> char {
    match style {
        DateStyle::DayMonthYearDots => '.',
        DateStyle::DayMonthYearSlashes | DateStyle::MonthDayYear => '/',
        DateStyle::DayMonthYearDashes | DateStyle::YearMonthDay => '-',
    }
}

const SEPARATORS: [char; 3] = ['.', '/', '-'];

/// How many bytes (all ASCII) every date takes that [`write`] makes.
const LEN: usize = 10;

/// `date` in `style`: day and month with two digits, the year with four.
pub(crate) fn write(style: DateStyle, date: Date) -> String {
    let (year, month, day) = (date.year(), date.month(), date.day());
    let s = separator(style);
    match order(style) {
        Order::DayMonthYear => format!("{day:02}{s}{month:02}{s}{year:04}"),
        Order::MonthDayYear => format!("{month:02}{s}{day:02}{s}{year:04}"),
        Order::YearMonthDay => format!("{year:04}{s}{month:02}{s}{day:02}"),
    }
}

/// Reads a date typed by a person whose dates are in `style`; day and month
/// may have one digit, and white space around the numbers is ignored.
///
/// The year first (`2026-12-31`, also with `/` or `.`) and `31.12.2026` mean
/// one day only, so they are read in every style. With `/` or `-` and the
/// year last, a text could mean two days (`03/04/2026`): it is read in the
/// order of `style` only, and refused if `style` has the year first. Years
/// need four digits.
pub(crate) fn read(style: DateStyle, text: &str) -> Result<Date, DateInputError> {
    let separator = text.chars().find(|c| SEPARATORS.contains(c)).ok_or(DateInputError::Format)?;
    let mut parts = text.split(separator).map(str::trim);
    let (Some(first), Some(second), Some(third), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(DateInputError::Format);
    };
    let order = match (first.len(), third.len()) {
        (4, 1..=2) => Order::YearMonthDay,
        (1..=2, 4) if separator == '.' => Order::DayMonthYear,
        (1..=2, 4) if order(style) != Order::YearMonthDay => order(style),
        _ => return Err(DateInputError::Format),
    };
    let (year, month, day) = match order {
        Order::DayMonthYear => (third, second, first),
        Order::MonthDayYear => (third, first, second),
        Order::YearMonthDay => (first, second, third),
    };
    let (Some(year), Some(month), Some(day)) = (number(year, 4), number(month, 2), number(day, 2)) else {
        return Err(DateInputError::Format);
    };
    // Typed in the other order: say how dates are written here rather than
    // that the day doesn't exist.
    let by_style = separator != '.' && order != Order::YearMonthDay;
    if by_style && month > 12 && (1..=12).contains(&day) {
        return Err(DateInputError::Format);
    }
    let year = i32::try_from(year).map_err(|_| DateInputError::Format)?;
    match Date::new(year, month, day) {
        Some(date) => Ok(date),
        // A leap year has every day that a year out of range can have.
        None if Date::new(if is_leap(year) { 2024 } else { 2023 }, month, day).is_some() => {
            Err(DateInputError::OutOfRange)
        }
        None => Err(DateInputError::NoSuchDay),
    }
}

fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// One to `most` ASCII digits as a number.
fn number(text: &str, most: usize) -> Option<u32> {
    let digits = (1..=most).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// `text` for a screen reader: the dates in it that [`write`] made in
/// `style` with the month's name, so that a date is heard and not digits
/// with dots or slashes.
pub(crate) fn in_words(style: DateStyle, text: &str) -> Cow<'_, str> {
    let mut words = String::new();
    // Up to where `text` is in `words` already.
    let mut done = 0;
    let mut at = 0;
    while at + LEN <= text.len() {
        match written_at(style, text, at) {
            Some(date) => {
                words.push_str(&text[done..at]);
                words.push_str(&format_long_date(date));
                at += LEN;
                done = at;
            }
            None => at += 1,
        }
    }
    if done == 0 {
        return Cow::Borrowed(text);
    }
    words.push_str(&text[done..]);
    Cow::Owned(words)
}

/// The date [`write`] made in `style` that starts at the byte `at` of `text`
/// and is no part of a longer number or word.
fn written_at(style: DateStyle, text: &str, at: usize) -> Option<Date> {
    // The quick way out for nearly every byte.
    if !text.as_bytes()[at].is_ascii_digit() {
        return None;
    }
    let written = text.get(at..at + LEN)?;
    let joins = |c: char| c.is_alphanumeric() || SEPARATORS.contains(&c);
    if text[..at].chars().next_back().is_some_and(joins) {
        return None;
    }
    let mut after = text[at + LEN..].chars();
    match after.next() {
        // The end of a sentence, or a longer number.
        Some(c) if SEPARATORS.contains(&c) && after.next().is_some_and(char::is_alphanumeric) => return None,
        Some(c) if c.is_alphanumeric() => return None,
        _ => {}
    }
    read(style, written).ok().filter(|date| write(style, *date) == written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    /// Every style's own way to write 3 April 2026.
    const APRIL: [(DateStyle, &str); 5] = [
        (DateStyle::DayMonthYearDots, "03.04.2026"),
        (DateStyle::DayMonthYearSlashes, "03/04/2026"),
        (DateStyle::DayMonthYearDashes, "03-04-2026"),
        (DateStyle::MonthDayYear, "04/03/2026"),
        (DateStyle::YearMonthDay, "2026-04-03"),
    ];

    #[test]
    fn every_style_is_written_with_two_and_four_digits() {
        assert_eq!(APRIL.map(|(style, _)| style), DateStyle::ALL);
        for (style, shown) in APRIL {
            assert_eq!(write(style, d(2026, 4, 3)), shown);
        }
    }

    /// Whatever is shown can be typed back and is the same day: every day of
    /// four years around a leap day, and the ends of the calendar.
    #[test]
    fn what_a_style_shows_it_reads_as_the_same_day() {
        for style in DateStyle::ALL {
            let days = (0..4 * 366).map(|days| d(2023, 1, 1).add_days(days));
            for date in days.chain([Date::MIN, Date::MAX, d(2000, 2, 29), d(2026, 12, 31)]) {
                let shown = write(style, date);
                assert_eq!(shown.len(), LEN);
                assert_eq!(read(style, &shown), Ok(date), "{style:?} {shown}");
            }
        }
    }

    #[test]
    fn forms_that_mean_one_day_only_are_read_in_every_style() {
        for style in DateStyle::ALL {
            for text in [
                "2026-04-03",
                "2026-4-3",
                "2026/04/03",
                "2026.04.03",
                "03.04.2026",
                "3.4.2026",
                "3. 4. 2026",
                "  2026-04-03 ",
                "\u{a0}03.04.2026",
            ] {
                assert_eq!(read(style, text), Ok(d(2026, 4, 3)), "{style:?} {text:?}");
            }
        }
    }

    /// The same text means two days: only the order chosen decides, and
    /// without one it is refused.
    #[test]
    fn a_form_that_could_mean_two_days_is_read_in_the_chosen_order_only() {
        for text in ["03/04/2026", "3/4/2026", "03-04-2026", "3-4-2026"] {
            for style in [DateStyle::DayMonthYearDots, DateStyle::DayMonthYearSlashes, DateStyle::DayMonthYearDashes] {
                assert_eq!(read(style, text), Ok(d(2026, 4, 3)), "{style:?} {text}");
            }
            assert_eq!(read(DateStyle::MonthDayYear, text), Ok(d(2026, 3, 4)), "{text}");
            assert_eq!(read(DateStyle::YearMonthDay, text), Err(DateInputError::Format), "{text}");
        }
    }

    /// Only possible in the other order: never swapped, and the message
    /// shows the order rather than saying that the day doesn't exist.
    #[test]
    fn a_date_in_the_other_order_is_refused_and_not_swapped() {
        for (style, text) in [
            (DateStyle::MonthDayYear, "28/12/2026"),
            (DateStyle::MonthDayYear, "28-12-2026"),
            (DateStyle::DayMonthYearSlashes, "12/28/2026"),
            (DateStyle::DayMonthYearDots, "12/28/2026"),
            (DateStyle::YearMonthDay, "28/12/2026"),
            (DateStyle::YearMonthDay, "12/28/2026"),
        ] {
            assert_eq!(read(style, text), Err(DateInputError::Format), "{style:?} {text}");
        }
    }

    #[test]
    fn what_is_no_date_is_refused_with_the_reason() {
        for style in DateStyle::ALL {
            for malformed in [
                "",
                " ",
                "not a date",
                "20261231",
                "1.5.26",
                "01/05/26",
                "31.12.",
                "20226-05-01",
                "2026-05-01-",
                "1.5.2026.",
                "2026-05/01",
                "+1.05.2026",
                "001.05.2026",
                "1.5.2026 12:00",
                "٠١.٠٥.٢٠٢٦",
                "2026--01",
            ] {
                assert_eq!(read(style, malformed), Err(DateInputError::Format), "{style:?} {malformed:?}");
            }
            for impossible in ["2026-02-30", "31.04.2026", "29.02.2026", "2026-13-01", "00.01.2026", "1850-02-30"] {
                assert_eq!(read(style, impossible), Err(DateInputError::NoSuchDay), "{style:?} {impossible}");
            }
            for far in ["1850-05-01", "01.01.0999", "29.02.1848"] {
                assert_eq!(read(style, far), Err(DateInputError::OutOfRange), "{style:?} {far}");
            }
        }
        assert_eq!(read(DateStyle::DayMonthYearSlashes, "31/04/2026"), Err(DateInputError::NoSuchDay));
        assert_eq!(read(DateStyle::MonthDayYear, "02/30/2026"), Err(DateInputError::NoSuchDay));
        assert_eq!(read(DateStyle::MonthDayYear, "13/13/2026"), Err(DateInputError::NoSuchDay));
    }

    #[test]
    fn dates_in_a_text_are_said_with_the_month() {
        for (style, shown) in APRIL {
            assert_eq!(in_words(style, shown), "3 April 2026");
            assert_eq!(
                in_words(style, &format!("{shown} – {shown}, ({shown}) Übertrag am {shown}.")),
                "3 April 2026 – 3 April 2026, (3 April 2026) Übertrag am 3 April 2026."
            );
            assert_eq!(in_words(style, &format!("{shown} 14:30 · ä")), "3 April 2026 14:30 · ä");
        }
    }

    #[test]
    fn what_only_looks_like_a_date_is_said_as_it_is() {
        for (style, shown) in APRIL {
            for text in [
                format!("RE{shown}"),
                format!("1{shown}"),
                format!("{shown}7"),
                format!("{shown}.17"),
                format!("5-{shown}"),
                format!("{shown}a"),
                "99.99.2026 99/99/2026 2026-99-99".to_owned(),
                "Straße".to_owned(),
                "€€€€€€€€€€€€".to_owned(),
                String::new(),
            ] {
                assert!(matches!(in_words(style, &text), Cow::Borrowed(same) if same == text), "{style:?} {text}");
            }
        }
        assert_eq!(in_words(DateStyle::DayMonthYearDots, "2026-04-03"), "2026-04-03", "not the app's own form");
    }
}
