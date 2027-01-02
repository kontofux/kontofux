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

/// What a sync knows of an account's pending entries, beside those it read
/// with the booked ones.
///
/// Some banks name them only in a list of their own (FinTS `HKVMK`), which can
/// be missing while the booked entries are all there: an entry the app has is
/// gone only where the bank was asked and said so (see `kontofux_core::sync`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PendingReport {
    /// What came with the booked entries is all the bank says: it has no list
    /// of its own, or that wasn't needed. Every source without such a list.
    #[default]
    WithBooked,
    /// The pending entries come from the bank's own list and are all of it,
    /// also where there are none.
    Listed,
    /// The bank has a list of its own, and what is on it now isn't known.
    Unknown,
    /// Like [`Self::Unknown`]: the bank wants a TAN for its list, so it
    /// wasn't asked.
    NeedsTan,
}

/// How asking a bank for its own list of pending transactions failed, for not
/// asking it again right away (see `kontofux_core::sync`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PendingListFailure {
    /// The bank refused it for the account, or sent something unreadable; the
    /// dialog went on.
    Refused,
    /// No answer came, and the dialog was lost: the bank, or the network.
    ConnectionLost,
    /// The bank's answer ended the dialog.
    DialogEnded,
    /// The bank refused the login (the PIN, the access) with it or right
    /// after it.
    LoginRefused,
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
