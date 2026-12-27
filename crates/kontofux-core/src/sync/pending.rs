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
//!   whatever became of the bank's own list: the same answer would name it
//!   again, and one booked with another amount must not stay beside its booking.
//! - One from the bank's own list ([`keys::FROM_PENDING_LIST`]) goes with the
//!   next complete list, or with a statement that names pending entries
//!   itself. One that names none says nothing about it: banks that keep a list
//!   of their own leave them out there.
//! - Where the list stays away, an entry from it goes [`MAX_PENDING_DAYS`]
//!   after its day.
//!
//! A list is fetched after the booked entries and may still name what was
//! booked the same day ("sämtliche Vormerkposten des Tages", FinTS Messages
//! C.2.1.1.5): [`leave_out_booked`] takes that out.
//!
//! A bank that refuses its list, or ends the dialog over it, likely does so
//! again: it isn't asked for a while ([`Database::asks_for_pending_list`]).

use std::collections::{BTreeSet, HashMap};

use super::{end_to_end_reference, party, MAX_PENDING_SHIFT_DAYS};
use crate::extras::keys;
use crate::fingerprint::FingerprintKey;
use crate::{
    AccountLink, BankExtras, BookingStatus, Database, Date, Money, PendingListFailure, PendingReport, Transaction,
    TransactionSource,
};

/// How many days after its day an entry from the bank's list is kept while no
/// list comes. Transfers and direct debits are booked within days, and what
/// a card payment reserved (a hotel, a hired car) is booked or released within
/// about a month; an entry older than that is one whose booking wasn't
/// recognised, or that never got one.
pub(super) const MAX_PENDING_DAYS: i64 = 30;

/// After how many days the bank is asked for its list again once that failed. A
/// refusal costs a request, and may be over tomorrow; a lost connection a second
/// login, but was likely the network's. A dialog the bank ended may have been a
/// trouble of that day, too, the first time.
const PAUSE_DAYS: i64 = 1;

/// The same where the bank ended the dialog over it again, or refused the
/// login: each try costs a second login, perhaps with a TAN, or the remembered
/// PIN, and a bank changes such a thing with an update of its system, not from
/// day to day.
const LONG_PAUSE_DAYS: i64 = 7;

/// Whether `extras` say on `today` that the bank isn't asked for its list. A
/// day later than any pause ends (the clock was wrong then) counts for nothing.
fn is_paused(extras: &BankExtras, today: Date) -> bool {
    noted_pause(extras, today).is_some_and(|until| today < until)
}

/// Until when the list isn't or wasn't asked for, also if that is over: no list
/// came since the failure that was noted with it.
fn noted_pause(extras: &BankExtras, today: Date) -> Option<Date> {
    extras.get(keys::PENDING_LIST_PAUSED_UNTIL).filter(|until| *until <= today.add_days(LONG_PAUSE_DAYS))
}

/// Keeps in `extras` that the bank isn't asked for its list before `until`.
fn pause(extras: &mut BankExtras, until: Option<Date>) {
    if extras.get(keys::PENDING_LIST_PAUSED_UNTIL) == until {
        return;
    }
    let mut edited = extras.edit();
    edited.remove(keys::PENDING_LIST_PAUSED_UNTIL.number());
    edited.put(keys::PENDING_LIST_PAUSED_UNTIL, until);
    *extras = edited.build();
}

impl Database {
    /// Whether a sync on `today` asks the bank for its own list of pending
    /// transactions of the account of `link`: not for a while after that failed.
    ///
    /// A refusal is about the account. What ended the dialog is about the
    /// bank: its next answer, for another account of the connection, would do
    /// the same, one account after the other on each day.
    pub fn asks_for_pending_list(&self, link: &AccountLink, today: Date) -> bool {
        let account = self.account(link.account_id).map(|account| &account.extras);
        let connection = self.bank_connection(link.connection_id).map(|connection| &connection.extras);
        !account.into_iter().chain(connection).any(|extras| is_paused(extras, today))
    }

    /// Keeps what became on `today` of asking for that list: until when it
    /// isn't asked for, or, once it came, that nothing speaks against it.
    pub(super) fn note_pending_list(
        &mut self,
        account_id: u64,
        connection_id: u64,
        report: PendingReport,
        failure: Option<PendingListFailure>,
        today: Date,
    ) {
        let came = report == PendingReport::Listed;
        // Of the account, too: another account's list may have come since, and
        // the bank ends the dialog over this one's alone.
        let account = self.account(account_id).map(|account| &account.extras);
        let connection = self.bank_connection(connection_id).map(|connection| &connection.extras);
        let failed_before = account.into_iter().chain(connection).any(|extras| noted_pause(extras, today).is_some());
        let of_both = |days| (Some(Some(today.add_days(days))), Some(Some(today.add_days(days))));
        let (of_account, of_connection) = match failure {
            None if came => (Some(None), Some(None)),
            None => (None, None),
            Some(PendingListFailure::Refused) => (Some(Some(today.add_days(PAUSE_DAYS))), None),
            Some(PendingListFailure::ConnectionLost) => (None, Some(Some(today.add_days(PAUSE_DAYS)))),
            Some(PendingListFailure::DialogEnded) if !failed_before => of_both(PAUSE_DAYS),
            Some(PendingListFailure::DialogEnded | PendingListFailure::LoginRefused) => of_both(LONG_PAUSE_DAYS),
        };
        if let Some((until, account)) = of_account.zip(self.account_mut(account_id)) {
            pause(&mut account.extras, until);
        }
        if let Some((until, connection)) = of_connection.zip(self.bank_connection_mut(connection_id)) {
            pause(&mut connection.extras, until);
        }
    }
}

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
        if tx.extras.has(keys::FROM_PENDING_LIST) && tx.provenance.source == self.source {
            let too_old = day < self.today.add_days(-MAX_PENDING_DAYS);
            let gone = match self.report {
                PendingReport::Listed => self.complete,
                PendingReport::WithBooked => (self.complete && self.names_some) || too_old,
                PendingReport::Unknown | PendingReport::NeedsTan => too_old,
            };
            // The list knows no range.
            return day >= self.source_from && gone;
        }
        self.complete && day >= self.from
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
