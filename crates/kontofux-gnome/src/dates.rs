/* dates.rs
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

// Dates in the user interface: one way to show them, following the app's
// language (Preferences) rather than the system's `LC_TIME`, through
// translatable patterns; one way to read typed dates
// (`kontofux_core::Date::parse_input`: ISO and `DD.MM.YYYY`, so whatever
// `format_date` shows can be typed back); and the conversions from and to
// GLib.

use gettextrs::gettext;
use gtk::glib;
use kontofux_core::extras::Moment;
use kontofux_core::{Date, DateInputError, Timestamp};

use crate::i18n;

/// How far ahead a typed booking or value date may lie: anything later is
/// a typo (e.g. "20226"), which would make the Overview show that month.
const MAX_DAYS_AHEAD: i64 = 10 * 366;

/// Today's local date.
pub(crate) fn today() -> Date {
    glib::DateTime::now_local()
        .or_else(|_| glib::DateTime::now_utc())
        .ok()
        .and_then(|now| from_glib(&now))
        // Only if GLib can't read the clock at all.
        .unwrap_or(Date::MIN)
}

/// The calendar day of a GLib date-time (`None` outside the range of
/// [`Date`]).
pub(crate) fn from_glib(time: &glib::DateTime) -> Option<Date> {
    Date::new(time.year(), u32::try_from(time.month()).ok()?, u32::try_from(time.day_of_month()).ok()?)
}

/// Local midnight of `date`, for a `GtkCalendar`.
pub(crate) fn to_glib(date: Date) -> Option<glib::DateTime> {
    glib::DateTime::from_local(date.year(), date.month() as i32, date.day() as i32, 0, 0, 0.0).ok()
}

/// A date in numbers, e.g. "2026-04-15", or "15.04.2026" in German: the
/// form dates are shown in, and typed back into entry fields.
pub(crate) fn format_date(date: Date) -> String {
    // Translators: a date in numbers. Keep the three placeholders; {day} and
    // {month} have two digits, {year} four. Use "-" with the year first or
    // "." with the day first (German: "{day}.{month}.{year}"): only these
    // two forms can be typed back into date fields.
    fill_numeric(&gettext("{year}-{month}-{day}"), date)
}

/// A date with the month's name, e.g. "15 April 2026", for the day
/// headings of the transaction list.
pub(crate) fn format_long_date(date: Date) -> String {
    // Translators: a date with the month's name, e.g. "15 April 2026"
    // (German: "{day}. {month} {year}").
    gettext("{day} {month} {year}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_name(date.month()))
        .replace("{year}", &date.year().to_string())
}

/// A month heading, e.g. "April 2026".
pub(crate) fn format_month(year: i32, month: u32) -> String {
    // Translators: a month heading, e.g. "April 2026".
    gettext("{month} {year}").replace("{month}", &i18n::month_name(month)).replace("{year}", &year.to_string())
}

/// A short day for chart labels, e.g. "15 Apr".
pub(crate) fn format_short_day(date: Date) -> String {
    // Translators: a day on the balance chart's axis, e.g. "15 Apr"
    // (German: "{day}. {month}"); {month} is the abbreviated month name.
    gettext("{day} {month}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_abbr(date.month()))
}

/// A point in time in the local time zone, e.g. "2026-04-15 14:30".
pub(crate) fn format_timestamp(timestamp: Timestamp) -> String {
    let Some(time) = glib::DateTime::from_unix_local(timestamp.0).ok() else {
        return String::new();
    };
    let Some(date) = from_glib(&time) else {
        return String::new();
    };
    let clock = time.format("%H:%M").map(|text| text.to_string()).unwrap_or_default();
    with_time(date, &clock)
}

fn with_time(date: Date, clock: &str) -> String {
    // Translators: a date (formatted as above) and a time of day.
    gettext("{date} {time}").replace("{date}", &format_date(date)).replace("{time}", clock)
}

/// A day the bank gives, with its time where it has one: in the local time
/// zone if the bank says which one it means, else as it is.
pub(crate) fn format_moment(moment: Moment) -> String {
    let Some(time) = moment.time else { return format_date(moment.date) };
    let seconds = i64::from(time.seconds());
    match time.offset_minutes() {
        Some(offset) => {
            let utc = moment.date.day_number() * 24 * 60 * 60 + seconds - i64::from(offset) * 60;
            format_timestamp(Timestamp(utc))
        }
        None => with_time(moment.date, &format!("{:02}:{:02}", seconds / 3600, seconds / 60 % 60)),
    }
}

/// `pattern` with `{year}`, `{month}` and `{day}` filled in as numbers.
fn fill_numeric(pattern: &str, date: Date) -> String {
    pattern
        .replace("{year}", &format!("{:04}", date.year()))
        .replace("{month}", &format!("{:02}", date.month()))
        .replace("{day}", &format!("{:02}", date.day()))
}

/// Why a typed date was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryDateError {
    Input(DateInputError),
    /// After the latest date the field allows.
    TooLate,
}

/// The latest booking or value date a user may type, given `today`.
pub(crate) fn latest_booking_date(today: Date) -> Date {
    today.add_days(MAX_DAYS_AHEAD)
}

/// Reads a typed date (see [`Date::parse_input`]) no later than `latest`.
pub(crate) fn parse_entry(text: &str, latest: Date) -> Result<Date, EntryDateError> {
    let date = Date::parse_input(text).map_err(EntryDateError::Input)?;
    if date > latest {
        return Err(EntryDateError::TooLate);
    }
    Ok(date)
}

/// What is wrong with a typed date, for the field `field` (e.g. "Booking
/// date"); `too_late` says what [`EntryDateError::TooLate`] means for it.
pub(crate) fn entry_error_message(error: EntryDateError, field: &str, too_late: &str, today: Date) -> String {
    match error {
        EntryDateError::Input(DateInputError::Format) => {
            // Translators: {field} is e.g. "Booking date", {example} today's
            // date as dates are shown.
            gettext("{field}: enter a date like {example}.")
                .replace("{field}", field)
                .replace("{example}", &format_date(today))
        }
        EntryDateError::Input(DateInputError::NoSuchDay) => {
            gettext("{field}: this day doesn't exist.").replace("{field}", field)
        }
        EntryDateError::Input(DateInputError::OutOfRange) => {
            gettext("{field}: the year must lie between 1900 and 9999.").replace("{field}", field)
        }
        EntryDateError::TooLate => too_late.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn numeric_dates_are_padded_and_can_be_typed_back_in_both_patterns() {
        let date = d(2026, 5, 1);
        for (pattern, shown) in [("{year}-{month}-{day}", "2026-05-01"), ("{day}.{month}.{year}", "01.05.2026")] {
            assert_eq!(fill_numeric(pattern, date), shown);
            assert_eq!(parse_entry(shown, date), Ok(date), "{shown}");
        }
    }

    #[test]
    fn typed_dates_must_exist_and_not_lie_too_far_ahead() {
        let today = d(2026, 11, 16);
        let latest = latest_booking_date(today);
        assert_eq!(parse_entry("2026-02-30", latest), Err(EntryDateError::Input(DateInputError::NoSuchDay)));
        assert_eq!(parse_entry("31.04.2026", latest), Err(EntryDateError::Input(DateInputError::NoSuchDay)));
        assert_eq!(parse_entry("29.02.2025", latest), Err(EntryDateError::Input(DateInputError::NoSuchDay)));
        assert_eq!(parse_entry("29.02.2024", latest), Ok(d(2024, 2, 29)));
        assert_eq!(parse_entry("20226-05-01", latest), Err(EntryDateError::Input(DateInputError::Format)));
        assert_eq!(parse_entry("1899-12-31", latest), Err(EntryDateError::Input(DateInputError::OutOfRange)));
        assert_eq!(parse_entry("2036-11-16", latest), Ok(d(2036, 11, 16)));
        assert_eq!(parse_entry("2040-01-01", latest), Err(EntryDateError::TooLate));
        assert_eq!(parse_entry("2026-11-17", today), Err(EntryDateError::TooLate));
    }

    #[test]
    fn glib_dates_convert_both_ways() {
        let date = d(2024, 2, 29);
        assert_eq!(to_glib(date).as_ref().and_then(from_glib), Some(date));
    }
}
