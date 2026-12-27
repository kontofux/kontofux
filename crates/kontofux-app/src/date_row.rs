/* date_row.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What a field for a date holds and what is wrong with it: every form in
// which a date is typed uses it (in the GNOME app through its `date_row`).
//
// The text is read as it is typed, in the style of that moment, and the day
// is kept: when the user chooses another date format meanwhile, the field
// shows the same day in it, and never reads the old text in the new order.

use kontofux_core::Date;

use crate::dates::{self, DateInputError};
use crate::i18n::gettext;

/// What the text of a date field was read as.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Entered {
    /// No text.
    #[default]
    Nothing,
    Day(Date),
    /// A text that is no date, or could mean two.
    Unreadable(DateInputError),
}

impl Entered {
    /// Reads the text of a field.
    pub fn read(text: &str) -> Self {
        if text.trim().is_empty() {
            return Entered::Nothing;
        }
        dates::parse(text).map_or_else(Entered::Unreadable, Entered::Day)
    }

    pub fn day(self) -> Option<Date> {
        match self {
            Entered::Day(day) => Some(day),
            Entered::Nothing | Entered::Unreadable(_) => None,
        }
    }
}

/// The latest day a field takes, given today, and what to say about a later
/// one.
struct Latest {
    day: Box<dyn Fn(Date) -> Date>,
    too_late: String,
}

/// What a date field takes, and how messages call it.
pub struct DateRules {
    /// How messages about it begin, e.g. "Booking date".
    name: String,
    latest: Option<Latest>,
}

impl DateRules {
    /// A field called `name` that takes every date.
    pub fn new(name: &str) -> Self {
        Self { name: name.to_owned(), latest: None }
    }

    /// The field takes no day after `latest` of today; `too_late` says so.
    pub fn until(self, latest: impl Fn(Date) -> Date + 'static, too_late: &str) -> Self {
        Self { latest: Some(Latest { day: Box::new(latest), too_late: too_late.to_owned() }), ..self }
    }

    /// The day `entered`, `None` for an empty field, or what is wrong with
    /// it.
    pub fn check(&self, entered: Entered, today: Date) -> Result<Option<Date>, String> {
        match entered {
            Entered::Nothing => Ok(None),
            Entered::Unreadable(error) => Err(self.message(error, today)),
            Entered::Day(day) => match &self.latest {
                Some(latest) if day > (latest.day)(today) => Err(latest.too_late.clone()),
                _ => Ok(Some(day)),
            },
        }
    }

    /// [`Self::check`] for a field that must not be empty.
    pub fn check_required(&self, entered: Entered, today: Date) -> Result<Date, String> {
        self.check(entered, today)?.ok_or_else(|| self.message(DateInputError::Format, today))
    }

    fn message(&self, error: DateInputError, today: Date) -> String {
        dates::input_error_message(error, &self.name, today)
    }
}

/// The rules of the field that asks from which day on to fetch older data
/// from the bank.
pub fn first_day_rules() -> DateRules {
    DateRules::new(&first_day_label()).until(|today| today, &gettext("The first day can’t be in the future."))
}

/// The title of that field.
pub fn first_day_label() -> String {
    gettext("First Day")
}

/// What to say when the day `typed` was changed to `date`, an execution day of
/// the standing order: for a first execution the next one, for a last one the
/// one before, or a later one if there is none.
pub fn moved_note(typed: Date, date: Date) -> String {
    // Translators: both are dates, e.g. "31.12.2026 isn't an execution day of
    // this schedule. Changed to 01.01.2027."
    gettext("{typed} isn't an execution day of this schedule. Changed to {date}.")
        .replace("{typed}", &dates::format_date(typed))
        .replace("{date}", &dates::format_date(date))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn a_field_holds_nothing_a_day_or_what_can_t_be_read() {
        assert_eq!(Entered::read(""), Entered::Nothing);
        assert_eq!(Entered::read(" \t"), Entered::Nothing);
        assert_eq!(Entered::read(" 1.5.2026 "), Entered::Day(d(2026, 5, 1)));
        for text in ["1.5.", "soon", "1/5/2026"] {
            assert_eq!(Entered::read(text), Entered::Unreadable(DateInputError::Format), "{text}");
        }
        assert_eq!(Entered::read("2026-02-30").day(), None);
    }

    /// An unreadable date is never taken for none: a transfer would be sent
    /// at once instead of later.
    #[test]
    fn an_unreadable_date_is_a_problem_and_not_an_empty_field() {
        let (rules, today) = (DateRules::new("Execution date"), d(2026, 5, 1));
        assert_eq!(rules.check(Entered::Nothing, today), Ok(None));
        assert_eq!(rules.check(Entered::read("2026-05-04"), today), Ok(Some(d(2026, 5, 4))));
        assert_eq!(
            rules.check(Entered::read("4/5/2026"), today),
            Err("Execution date: enter a date like 2026-12-31.".into())
        );
        assert_eq!(
            rules.check(Entered::read("2026-04-31"), today),
            Err("Execution date: this day doesn't exist.".into())
        );
    }

    #[test]
    fn a_required_field_says_what_to_enter() {
        let (rules, today) = (DateRules::new("Booking date"), d(2026, 5, 1));
        assert_eq!(rules.check_required(Entered::read("2026-05-04"), today), Ok(d(2026, 5, 4)));
        assert_eq!(
            rules.check_required(Entered::Nothing, today),
            Err("Booking date: enter a date like 2026-12-31.".into())
        );
    }

    #[test]
    fn a_moved_day_is_named_with_the_one_that_was_typed() {
        assert_eq!(
            moved_note(d(2026, 12, 31), d(2027, 1, 1)),
            "2026-12-31 isn't an execution day of this schedule. Changed to 2027-01-01."
        );
    }

    #[test]
    fn the_latest_day_is_counted_from_today() {
        let rules = DateRules::new("Date").until(|today| today, "Not in the future.");
        let entered = Entered::read("2026-05-02");
        assert_eq!(rules.check(entered, d(2026, 5, 1)), Err("Not in the future.".into()));
        assert_eq!(rules.check(entered, d(2026, 5, 2)), Ok(Some(d(2026, 5, 2))));
    }
}
