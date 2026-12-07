/* booking.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How far the bank has got with an entry of an account: booked, or one of
//! the provisional states a bank shows before it books.

use serde::{Deserialize, Serialize};

/// Whether an entry is booked, and if not, what the bank announced.
///
/// Only [`BookingStatus::Booked`] counts as booked; the other states are
/// provisional: a sync or statement file replaces them and a booking
/// supersedes them (see `kontofux_core::sync`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BookingStatus {
    /// Finally booked on the account.
    Booked,
    /// Shown by the bank but not booked yet ("vorgemerkt"), e.g. a card
    /// payment.
    Pending,
    /// On the bank's books for a future date (camt `FUTR`), e.g. a
    /// scheduled debit: not booked yet, and not announced as pending.
    Future,
}

impl BookingStatus {
    /// Whether the entry is finally booked.
    pub fn is_booked(self) -> bool {
        self == Self::Booked
    }

    /// The status after the user says whether the entry is booked: a
    /// provisional entry keeps what the bank announced unless it becomes
    /// booked; a booked one marked as not booked becomes pending.
    #[must_use]
    pub fn with_booked(self, booked: bool) -> Self {
        match (booked, self) {
            (true, _) => Self::Booked,
            (false, Self::Booked) => Self::Pending,
            (false, provisional) => provisional,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BookingStatus::{self, Booked, Future, Pending};

    #[test]
    fn only_booked_counts_as_booked() {
        assert_eq!([Booked, Pending, Future].map(BookingStatus::is_booked), [true, false, false]);
    }

    #[test]
    fn marking_as_booked_books_every_status() {
        assert_eq!([Booked, Pending, Future].map(|status| status.with_booked(true)), [Booked; 3]);
    }

    #[test]
    fn marking_as_not_booked_keeps_what_the_bank_announced() {
        assert_eq!([Booked, Pending, Future].map(|status| status.with_booked(false)), [Pending, Pending, Future]);
    }
}
