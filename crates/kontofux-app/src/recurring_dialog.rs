/* recurring_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The checks of "Mark as Recurring" (the GNOME app's `recurring_dialog`
// is the dialog): why transactions can't be marked as one recurring
// payment, and when the next payment may be.

use kontofux_core::reports::{Cadence, ProposalError};
use kontofux_core::Date;

use crate::dates;
use crate::i18n::gettext;

/// The next payment may lie at most this many days ahead.
pub const MAX_DAYS_AHEAD: i64 = 4 * 366;

/// The position of `cadence` in the "Repeats" list ([`Cadence::ALL`]).
pub fn cadence_position(cadence: Cadence) -> u32 {
    Cadence::ALL.iter().position(|&c| c == cadence).unwrap_or(2) as u32
}

/// Why transactions can't be marked as one recurring payment, in words.
pub fn proposal_error_message(error: ProposalError) -> String {
    match error {
        ProposalError::NoPayee => gettext("This transaction names no counterparty to recognise its payments by."),
        ProposalError::Mixed => {
            gettext("Only payments of one counterparty in one direction can be marked as one recurring payment.")
        }
    }
}

/// What is wrong with the next date `next`, if anything: it must follow
/// the latest payment `last` and lie at most four years after `today`.
pub fn next_date_problem(next: Date, last: Date, today: Date) -> Option<String> {
    if next <= last {
        // Translators: {date} e.g. "3 Nov 2026".
        Some(
            gettext("The next payment must come after the latest one on {date}.")
                .replace("{date}", &dates::format_date(last)),
        )
    } else if next > today.add_days(MAX_DAYS_AHEAD) {
        Some(gettext("The next payment must lie within the next four years."))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn every_cadence_has_its_place_in_the_list() {
        for (index, &cadence) in Cadence::ALL.iter().enumerate() {
            assert_eq!(cadence_position(cadence) as usize, index);
        }
    }

    #[test]
    fn the_next_payment_follows_the_latest_and_lies_within_four_years() {
        let (last, today) = (date(2026, 10, 3), date(2026, 11, 17));
        assert!(next_date_problem(date(2026, 10, 3), last, today).is_some(), "not on the latest");
        assert!(next_date_problem(date(2026, 9, 1), last, today).is_some(), "not before it");
        assert_eq!(next_date_problem(date(2026, 11, 3), last, today), None, "also in the past");
        assert_eq!(next_date_problem(date(2030, 11, 17), last, today), None);
        assert!(next_date_problem(date(2031, 1, 1), last, today).is_some());
    }

    #[test]
    fn every_reason_a_proposal_fails_has_a_message() {
        for error in [ProposalError::NoPayee, ProposalError::Mixed] {
            assert!(!proposal_error_message(error).is_empty());
        }
    }
}
