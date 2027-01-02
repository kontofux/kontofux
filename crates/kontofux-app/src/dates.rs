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

// Dates in the user interface: the one way to show them and the one way to
// read typed ones. (`guard`, a test, looks for dates written by hand elsewhere.)
//
// Dates in numbers follow the style the user chose in Preferences, else the
// system's date format (`LC_TIME`), which the frontend asks for at start
// (`set_system_style`), else the habit of the app's language. What is shown
// can always be typed back (`numeric`). Names of months, and the order of
// day and month next to them, belong to the language of the texts.
//
// The style is one value for the whole process, as the translator is
// (`i18n`): texts are made in many places, also on worker threads, and none
// may be forgotten. Whatever machines read (the database, the bank, files
// and their names, logs) uses `Date` itself, whose `Display` is always
// YYYY-MM-DD, never this module.
//
// The local time comes from `kontofux_platform::time`; the GNOME app's
// `dates` converts dates from and to GLib's.

#[cfg(test)]
mod guard;
mod numeric;
mod system;

use std::borrow::Cow;
use std::sync::atomic::{AtomicU8, Ordering};

use kontofux_core::extras::Moment;
use kontofux_core::{Date, DateStyle, Timestamp};
use kontofux_platform::time;

use crate::i18n::{self, gettext};

pub use numeric::DateInputError;
pub use system::{sample_day, system_style};

/// How far ahead a typed booking or value date may lie: anything later is
/// a typo (e.g. "20226"), which would make the Overview show that month.
const MAX_DAYS_AHEAD: i64 = 10 * 366;

/// A style, or none: zero, else its place in [`DateStyle::ALL`] plus one.
struct StyleCell(AtomicU8);

impl StyleCell {
    const fn none() -> Self {
        Self(AtomicU8::new(0))
    }

    fn set(&self, style: Option<DateStyle>) {
        let place = style.and_then(|style| DateStyle::ALL.iter().position(|one| *one == style));
        self.0.store(place.map_or(0, |place| place as u8 + 1), Ordering::Relaxed);
    }

    fn get(&self) -> Option<DateStyle> {
        let place = self.0.load(Ordering::Relaxed).checked_sub(1)?;
        DateStyle::ALL.get(usize::from(place)).copied()
    }
}

/// What the user chose in Preferences.
static CHOSEN: StyleCell = StyleCell::none();
/// The system's date format.
static SYSTEM: StyleCell = StyleCell::none();

/// Makes `style` the one of the system's date format (see
/// [`system_style`]). The frontend calls it at start.
pub fn set_system_style(style: Option<DateStyle>) {
    SYSTEM.set(style);
}

/// Makes `style` the one dates are shown and read in from now on, or the
/// system's. The application calls it with the user's settings.
pub(crate) fn set_chosen_style(style: Option<DateStyle>) {
    CHOSEN.set(style);
}

/// The style dates are shown and read in now.
pub fn style() -> DateStyle {
    CHOSEN.get().unwrap_or_else(default_style)
}

/// The style without a choice of the user's: the system's, or the
/// language's where the system has none.
fn default_style() -> DateStyle {
    SYSTEM.get().unwrap_or_else(language_style)
}

fn language_style() -> DateStyle {
    // Translators: the usual order and separator of a date in numbers, where
    // the system has no date format. Keep the three placeholders. Known are
    // {day}.{month}.{year} (German), {day}/{month}/{year},
    // {day}-{month}-{year}, {month}/{day}/{year} and {year}-{month}-{day}.
    let pattern = gettext("{year}-{month}-{day}");
    let sample = sample_day();
    let sample = pattern
        .replace("{year}", &sample.year().to_string())
        .replace("{month}", &sample.month().to_string())
        .replace("{day}", &sample.day().to_string());
    system::style_of_sample(&sample).unwrap_or(DateStyle::YearMonthDay)
}

/// Today's local date.
pub fn today() -> Date {
    time::today()
}

/// A date in numbers, e.g. "31.12.2026", in the user's style: the form
/// dates are shown in, and typed back into entry fields.
pub fn format_date(date: Date) -> String {
    numeric::write(style(), date)
}

/// How `style` (`None`: the default) looks, by the last day of `today`'s
/// year: which number is the day can't be mistaken.
pub(crate) fn example(style: Option<DateStyle>, today: Date) -> String {
    let last_day = Date::new(today.year(), 12, 31).unwrap_or(Date::MAX);
    numeric::write(style.unwrap_or_else(default_style), last_day)
}

/// `text`, which holds dates as [`format_date`] shows them, for a screen
/// reader: with the names of their months.
pub fn in_words(text: &str) -> Cow<'_, str> {
    numeric::in_words(style(), text)
}

/// A date with the month's name, e.g. "15 April 2026", for the day
/// headings of the transaction list, and wherever a date is said rather
/// than shown (screen readers).
pub fn format_long_date(date: Date) -> String {
    // Translators: a date with the month's name, e.g. "15 April 2026"
    // (German: "{day}. {month} {year}").
    gettext("{day} {month} {year}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_name(date.month()))
        .replace("{year}", &date.year().to_string())
}

/// A month heading, e.g. "April 2026".
pub fn format_month(year: i32, month: u32) -> String {
    // Translators: a month heading, e.g. "April 2026".
    gettext("{month} {year}").replace("{month}", &i18n::month_name(month)).replace("{year}", &year.to_string())
}

/// A day with its month's name, e.g. "28 November".
pub(crate) fn format_day_and_month(date: Date) -> String {
    // Translators: a day with its month's name, e.g. "28 November" (German:
    // "{day}. {month}").
    gettext("{day} {month}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_name(date.month()))
}

/// A short day for chart labels, e.g. "15 Apr".
pub fn format_short_day(date: Date) -> String {
    // Translators: a day on the balance chart's axis, e.g. "15 Apr"
    // (German: "{day}. {month}"); {month} is the abbreviated month name.
    gettext("{day} {month}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_abbr(date.month()))
}

/// A day with its abbreviated month and the year, e.g. "28 Oct 2025".
pub(crate) fn format_short_date(date: Date) -> String {
    // Translators: a date with the abbreviated month, e.g. "28 Oct 2025"
    // (German: "{day}. {month} {year}").
    gettext("{day} {month} {year}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &i18n::month_abbr(date.month()))
        .replace("{year}", &date.year().to_string())
}

/// A month on a chart's axis, e.g. "Nov".
pub(crate) fn format_axis_month(month: u32) -> String {
    i18n::month_abbr(month)
}

/// A month on a chart's axis with its year, e.g. "Jan '27".
pub(crate) fn format_axis_month_and_year(year: i32, month: u32) -> String {
    // Translators: a month and a two-digit year on the chart's axis,
    // e.g. "Jan '27".
    gettext("{month} '{year}").replace("{month}", &i18n::month_abbr(month)).replace("{year}", &short_year(year))
}

/// The quarter `date` is in on a chart's axis, e.g. "Q3 '26".
pub(crate) fn format_axis_quarter(date: Date) -> String {
    let quarter = (date.month() - 1) / 3 + 1;
    // Translators: a quarter on the balance chart's axis, e.g.
    // "Q3 '26": {quarter} is 1 to 4, {year} the year's last two
    // digits.
    gettext("Q{quarter} '{year}").replace("{quarter}", &quarter.to_string()).replace("{year}", &short_year(date.year()))
}

/// The last two digits of `year`.
fn short_year(year: i32) -> String {
    format!("{:02}", year.rem_euclid(100))
}

/// A time of day, e.g. "14:30".
pub(crate) fn format_clock(hour: u32, minute: u32) -> String {
    format!("{hour:02}:{minute:02}")
}

/// A point in time in the local time zone, e.g. "31.12.2026 14:30".
pub fn format_timestamp(timestamp: Timestamp) -> String {
    let Some(time) = time::local_time(timestamp) else {
        return String::new();
    };
    with_time(time.date, &format_clock(time.hour, time.minute))
}

fn with_time(date: Date, clock: &str) -> String {
    // Translators: a date (formatted as above) and a time of day.
    gettext("{date} {time}").replace("{date}", &format_date(date)).replace("{time}", clock)
}

/// A day the bank gives, with its time where it has one: in the local time
/// zone if the bank says which one it means, else as it is.
pub fn format_moment(moment: Moment) -> String {
    let Some(time) = moment.time else { return format_date(moment.date) };
    let seconds = time.seconds();
    match time.offset_minutes() {
        Some(offset) => {
            let utc = moment.date.day_number() * 24 * 60 * 60 + i64::from(seconds) - i64::from(offset) * 60;
            format_timestamp(Timestamp(utc))
        }
        None => with_time(moment.date, &format_clock(seconds / 3600, seconds / 60 % 60)),
    }
}

/// The latest booking or value date a user may type, given `today`.
pub fn latest_booking_date(today: Date) -> Date {
    today.add_days(MAX_DAYS_AHEAD)
}

/// Reads a typed date: as dates are shown, or in another form that can only
/// mean one day (ISO always). A form that could mean two days is read in the
/// user's order or refused, never guessed.
pub fn parse(text: &str) -> Result<Date, DateInputError> {
    numeric::read(style(), text)
}

/// What is wrong with a typed date, for the field `field` (e.g. "Booking
/// date").
pub(crate) fn input_error_message(error: DateInputError, field: &str, today: Date) -> String {
    match error {
        DateInputError::Format => {
            // Translators: {field} is e.g. "Booking date", {example} a date
            // as dates are shown.
            gettext("{field}: enter a date like {example}.")
                .replace("{field}", field)
                .replace("{example}", &example(Some(style()), today))
        }
        DateInputError::NoSuchDay => gettext("{field}: this day doesn't exist.").replace("{field}", field),
        DateInputError::OutOfRange => {
            gettext("{field}: the year must lie between 1900 and 9999.").replace("{field}", field)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No test here changes the style of the process: other tests run beside
    // them. `tests/date_style.rs` does, in a process of its own.

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn a_style_cell_holds_every_style_and_none() {
        let cell = StyleCell::none();
        assert_eq!(cell.get(), None);
        for style in DateStyle::ALL.map(Some).into_iter().chain([None]) {
            cell.set(style);
            assert_eq!(cell.get(), style);
        }
    }

    #[test]
    fn without_a_system_style_the_language_decides() {
        // No translator is installed in tests: English.
        assert_eq!(style(), DateStyle::YearMonthDay);
        assert_eq!(format_date(d(2026, 5, 1)), "2026-05-01");
        assert_eq!(parse("01.05.2026"), Ok(d(2026, 5, 1)));
    }

    #[test]
    fn the_example_tells_day_and_month_apart() {
        let today = d(2026, 4, 3);
        let shown = DateStyle::ALL.map(|style| example(Some(style), today));
        assert_eq!(shown, ["31.12.2026", "31/12/2026", "31-12-2026", "12/31/2026", "2026-12-31"]);
        assert_eq!(example(None, today), "2026-12-31");
    }

    #[test]
    fn dates_with_the_month_s_name_follow_the_language() {
        let date = d(2026, 11, 8);
        assert_eq!(format_long_date(date), "8 November 2026");
        assert_eq!(format_day_and_month(date), "8 November");
        assert_eq!(format_short_date(date), "8 Nov 2026");
        assert_eq!(format_short_day(date), "8 Nov");
        assert_eq!(format_axis_quarter(date), "Q4 '26");
        assert_eq!(format_axis_month_and_year(2107, 1), "Jan '07");
    }

    #[test]
    fn booking_dates_lie_at_most_ten_years_ahead() {
        assert_eq!(latest_booking_date(d(2026, 11, 16)), d(2036, 11, 23));
    }

    #[test]
    fn a_refused_date_is_explained_with_an_example() {
        let text = |typed: &str| input_error_message(parse(typed).unwrap_err(), "Booking date", d(2026, 4, 3));
        assert_eq!(text("03/04/2026"), "Booking date: enter a date like 2026-12-31.");
        assert_eq!(text("20226-04-03"), "Booking date: enter a date like 2026-12-31.");
        assert_eq!(text("2026-04-31"), "Booking date: this day doesn't exist.");
        assert_eq!(text("1026-04-30"), "Booking date: the year must lie between 1900 and 9999.");
    }
}
