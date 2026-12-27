/* sync/pending.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Which stored pending entries a bank sync replaces (`Replaces`), where a
//! bank may name them in two places: with the booked entries, and in a list
//! of its own that can be missing while the rest is there
//! ([`PendingReport`]).
//!
//! An entry that no booking of the batch succeeds goes only when the bank says
//! that it isn't pending any more:
//!
//! - One that came with the booked entries goes with every complete report,
//!   unless the bank has a list of its own that didn't come.
//! - One from the bank's own list ([`keys::FROM_PENDING_LIST`]) goes with the
//!   next complete list, or with a statement that names pending entries
//!   itself. One that names none says nothing about it: banks that keep a list
//!   of their own leave them out there.
//! - Where the list stays away, an entry goes [`MAX_PENDING_DAYS`] after its
//!   day.
//!
//! A list is fetched after the booked entries and may still name what was
//! booked the same day ("sämtliche Vormerkposten des Tages", FinTS Messages
//! C.2.1.1.5): [`leave_out_booked`] takes that out.

use std::collections::{BTreeSet, HashMap};

use super::{end_to_end_reference, party, MAX_PENDING_SHIFT_DAYS};
use crate::extras::keys;
use crate::fingerprint::FingerprintKey;
use crate::{BookingStatus, Date, Money, PendingReport, Transaction, TransactionSource};

/// How many days after its day a pending entry is kept while the bank's list
/// doesn't come. Transfers and direct debits are booked within days, and what
/// a card payment reserved (a hotel, a hired car) is booked or released within
/// about a month; an entry older than that is one whose booking wasn't
/// recognised, or that never got one.
pub(super) const MAX_PENDING_DAYS: i64 = 30;

/// Which stored pending entries a batch of a bank sync replaces, besides those
/// a booking of it succeeds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Replaces {
    /// Where the batch comes from.
    pub source: TransactionSource,
    pub report: PendingReport,
    /// Whether the batch has all the bank holds for its range.
    pub complete: bool,
    /// Whether the batch has pending entries.
    pub names_some: bool,
    /// The first day of its range.
    pub from: Date,
    /// The first day the source keeps the account's entries from.
    pub source_from: Date,
    /// The day of the sync.
    pub today: Date,
}

impl Replaces {
    /// Whether the batch replaces the stored pending entry `tx`.
    pub fn covers(&self, tx: &Transaction) -> bool {
        let day = tx.booking_date;
        let too_old = day < self.today.add_days(-MAX_PENDING_DAYS);
        if tx.extras.has(keys::FROM_PENDING_LIST) && tx.provenance.source == self.source {
            // The list knows no range.
            let named = match self.report {
                PendingReport::Listed => true,
                PendingReport::WithBooked => self.names_some,
                PendingReport::Unknown | PendingReport::NeedsTan => false,
            };
            return day >= self.source_from && (too_old || (self.complete && named));
        }
        // An entry for a future day is only ever named with the booked ones.
        let known = tx.status == BookingStatus::Future
            || matches!(self.report, PendingReport::WithBooked | PendingReport::Listed);
        self.complete && day >= self.from && (known || too_old)
    }
}

/// Whether a batch with `report` says which entries are pending: where the
/// bank's list didn't come, the pending entries it has are not all.
pub(super) fn names_pending(report: PendingReport) -> bool {
    matches!(report, PendingReport::WithBooked | PendingReport::Listed)
}

/// Notes on the pending entries of `entries` that they come from the bank's
/// own list.
pub(super) fn mark_listed(entries: &mut [Transaction]) {
    for tx in entries.iter_mut().filter(|tx| tx.status == BookingStatus::Pending) {
        let mut extras = tx.extras.edit();
        extras.mark(keys::FROM_PENDING_LIST, true);
        tx.extras = extras.build();
    }
}

/// Takes the pending entries out of `entries`, a batch with the bank's own
/// list, that the batch has as booked too, each for one booking: the same
/// end-to-end reference and amount, booked on the entry's day or soon after;
/// or, on the same day, the same content, or the same amount and counterparty.
///
/// Of two equal payments of a day, one booked and one still pending, the
/// pending one is left out until it is booked as well: that is better than
/// every payment twice at a bank that lists what it booked today.
pub(super) fn leave_out_booked(entries: &mut Vec<Transaction>) {
    let mut booked_as = vec![false; entries.len()];
    let mut left_out = vec![false; entries.len()];
    let criteria: [fn(&Transaction) -> Option<Same<'_>>; 3] = [
        |tx| end_to_end_reference(tx).map(|reference| Same::Reference(tx.amount, reference)),
        |tx| Some(Same::Content(tx.fingerprint_key())),
        |tx| Some(Same::Party(tx.amount, tx.booking_date, party(tx)?)),
    ];
    for same in criteria {
        let listed: Vec<usize> = (0..entries.len())
            .filter(|&index| entries[index].status == BookingStatus::Pending && !left_out[index])
            .collect();
        if listed.is_empty() {
            break;
        }
        let mut booked: HashMap<Same<'_>, BTreeSet<(Date, usize)>> = HashMap::new();
        for (index, tx) in entries.iter().enumerate().filter(|(index, tx)| tx.status.is_booked() && !booked_as[*index])
        {
            if let Some(key) = same(tx) {
                booked.entry(key).or_default().insert((tx.booking_date, index));
            }
        }
        for index in listed {
            let day = entries[index].booking_date;
            let Some(bookings) = same(&entries[index]).and_then(|key| booked.get_mut(&key)) else { continue };
            // Only a reference recognises a booking of a later day.
            let soon_after = (day, 0)..=(day.add_days(MAX_PENDING_SHIFT_DAYS), usize::MAX);
            let first = bookings.range(soon_after).next().copied();
            if let Some(booking) = first {
                bookings.remove(&booking);
                booked_as[booking.1] = true;
                left_out[index] = true;
            }
        }
    }
    let mut left_out = left_out.into_iter();
    entries.retain(|_| !left_out.next().unwrap_or(false));
}

/// What a listed entry and its booking have in common.
#[derive(PartialEq, Eq, Hash)]
enum Same<'a> {
    Reference(Money, &'a str),
    Content(FingerprintKey),
    Party(Money, Date, String),
}
