/* sync/overlap.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Bookings an account has from two sources whose texts differ: what an
//! entry of a sync the usual rules (and the cross-source keys among them)
//! don't recognise may be of the account's bookings from elsewhere. Compared
//! are
//!
//! - after a new source took an account over (`AccountLink::source_start`,
//!   see `crate::bank_link::switch`) the days around that one, from
//!   [`crate::SOURCE_OVERLAP_DAYS`] before it to [`POSSIBLE_DUPLICATE_DAYS`]
//!   after, with the bookings of every other source;
//! - otherwise, in every sync of an account with bookings from files, all
//!   its entries, with those bookings: a file first, the bank second. The
//!   other way round the import asks the user (`crate::import::duplicates`).
//!
//! When in doubt, an entry is kept and marked as a possible duplicate
//! (`keys::POSSIBLE_DUPLICATE`): a visible duplicate is better than a lost
//! booking (card payments are often booked days later, with an earlier
//! date). Only an entry that is sure to be such a booking is matched (and
//! left out, see `crate::sync`): of the same amount as exactly one such
//! booking near it, which no other booked entry of the whole batch (also
//! those left out before the overlap, and those after it) is near, whose days
//! around it the batch covers completely; pending entries of the batch claim
//! too (the booking they will be). Near is a booking date at most
//! [`POSSIBLE_DUPLICATE_DAYS`] days away, or one that is the other's value
//! date (as for an import). And they must agree: booked on the same day and
//! not by two different names, or at most those days apart by the same one
//! (`duplicates::same_party`, stricter than what an import proposes: here
//! nobody is asked). A booking the user moved to another account only marks.
//! A new pending entry with such a booking near it is marked: until it is
//! booked, it may be that one twice.
//!
//! A matched entry that succeeds the bank's own pending entry goes with it,
//! and the booking gets that entry's user data (`crate::sync`). One that
//! succeeds a pending entry of another source is that one's booking and
//! kept: after a switch unmarked, as the earlier source hadn't booked it;
//! where files are compared marked, as another file may hold both.
//!
//! That a match needs those days is why the syncs read more of them before
//! the overlap than they keep (`Database::reads_bookings_from`), and why the
//! copy of a booking of the last days before a sync is stored and marked,
//! as is one of the first days a first sync reads. A match is noted on the
//! booking, and the entry recognised by that from then on
//! (`super::also_reported`): judged again, it could turn out otherwise once
//! more is read.
//!
//! An entry with no such booking near it can't be a duplicate and isn't
//! marked, but for one from before a new source's first day where some
//! booking of another source in or near the overlap is left over: the
//! earlier source kept those days, so it may be one of its bookings with
//! another amount or day. Nor is one that succeeds a pending entry of the
//! earlier source: that one hadn't booked it.

use std::collections::{HashMap, HashSet};

use super::recognise::{Bookings, Entry};
use crate::import::duplicates::{same_party, BookingKey};
use crate::{Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// Whose bookings entries are compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Others {
    /// Every other source's: the new one just took the account over.
    EarlierSource,
    /// Those of statement files.
    Files,
}

/// The days of a merge that overlap with other sources of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Overlap {
    /// The first day of the overlap.
    pub(crate) from: Date,
    /// The day the new source took over; from it on, an entry with no
    /// booking of its amount near it is new (all of them for files).
    pub(crate) start: Date,
    /// The new source.
    pub(crate) source: TransactionSource,
    /// The days the batch reports completely; `None` for an incomplete
    /// report, which can't show that no other entry is a booking.
    pub(crate) range: Option<(Date, Date)>,
    /// The booked entries of the batch left out before the overlap: they
    /// may be the bookings near its start too.
    pub(crate) left_out: Vec<BookingKey>,
    pub(crate) others: Others,
}

impl Overlap {
    /// Whether `tx` is a booking an entry may be.
    fn compares(&self, tx: &Transaction) -> bool {
        let other = match (self.others, tx.provenance.source) {
            (_, TransactionSource::Manual) => false,
            (Others::EarlierSource, source) => source != self.source,
            (Others::Files, source) => matches!(source, TransactionSource::FileImport(_)),
        };
        other && tx.status.is_booked()
    }
}

/// Bookings by amount and day, for finding those near an entry.
#[derive(Default)]
struct NearBookings {
    /// The booking dates and the indices (into the stored transactions), in
    /// order.
    by_day: HashMap<Money, Vec<(Date, usize)>>,
    by_value_day: HashMap<(Money, Date), Vec<usize>>,
}

impl NearBookings {
    fn of<'a>(bookings: impl Iterator<Item = (usize, &'a Transaction)>) -> Self {
        let mut near = Self::default();
        for (index, tx) in bookings {
            near.by_day.entry(tx.amount).or_default().push((tx.booking_date, index));
            if let Some(value_date) = tx.value_date {
                near.by_value_day.entry((tx.amount, value_date)).or_default().push(index);
            }
        }
        near.by_day.values_mut().for_each(|days| days.sort_unstable());
        near
    }

    fn any_from(&self, first: Date) -> bool {
        self.by_day.values().any(|days| days.last().is_some_and(|(day, _)| *day >= first))
    }

    /// The indices of the bookings near `entry`, each once.
    fn near(&self, entry: &BookingKey) -> Vec<usize> {
        let days = self.by_day.get(&entry.amount).map(Vec::as_slice).unwrap_or_default();
        let booked_between = |first: Date, last: Date| {
            let start = days.partition_point(|(day, _)| *day < first);
            days[start..].iter().take_while(move |(day, _)| *day <= last).map(|(_, index)| *index)
        };
        let day = entry.booking_date;
        let around = booked_between(day.add_days(-POSSIBLE_DUPLICATE_DAYS), day.add_days(POSSIBLE_DUPLICATE_DAYS));
        let on_value_date = entry.value_date.into_iter().flat_map(|day| booked_between(day, day));
        let valued = self.by_value_day.get(&(entry.amount, day)).into_iter().flatten().copied();
        let mut near: Vec<usize> = around.chain(on_value_date).chain(valued).collect();
        near.sort_unstable();
        near.dedup();
        near
    }
}

/// What becomes of an entry in the overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// It is the booking at this index (into the stored transactions) the
    /// account has from another source: left out unless it succeeds a
    /// pending entry of another source.
    Matched(usize),
    /// It may be one: stored, and marked.
    Unmatched,
}

/// For each entry of `incoming`, what becomes of it in the `overlap`:
/// `None` for one outside it, or not new (`entries`); a pending one is
/// marked if such a booking is near it (until it is booked, it may be that
/// one twice), else `None`. Only booked transactions among `bookings` from
/// the sources compared that no entry is (`recognised`) count.
pub(super) fn judge(
    bookings: &Bookings<'_>,
    incoming: &[Transaction],
    entries: &[Entry],
    recognised: &HashSet<usize>,
    overlap: &Overlap,
) -> Vec<Option<Verdict>> {
    let mut verdicts = vec![None; incoming.len()];
    let in_overlap: Vec<usize> =
        (0..incoming.len()).filter(|&i| entries[i] == Entry::New && incoming[i].booking_date >= overlap.from).collect();
    if in_overlap.is_empty() {
        return verdicts;
    }
    let others = NearBookings::of(
        bookings.stored.iter().copied().filter(|(index, tx)| overlap.compares(tx) && !recognised.contains(index)),
    );
    if !others.any_from(overlap.from.add_days(-POSSIBLE_DUPLICATE_DAYS)) {
        return verdicts;
    }
    // Every entry of the batch may be the booking near it, also a pending
    // one (the booking it will be).
    let claimants = incoming.iter().map(BookingKey::of).chain(overlap.left_out.iter().copied());
    let mut uses: HashMap<usize, usize> = HashMap::new();
    for index in claimants.flat_map(|key| others.near(&key)) {
        *uses.entry(index).or_default() += 1;
    }
    let covered = |booked: Date| {
        overlap.range.is_some_and(|(from, to)| {
            booked.add_days(-POSSIBLE_DUPLICATE_DAYS) >= from && booked.add_days(POSSIBLE_DUPLICATE_DAYS) <= to
        })
    };
    let agree = |tx: &Transaction, stored: &Transaction| match tx.booking_date.days_until(stored.booking_date).abs() {
        0 => same_party(tx, stored) != Some(false),
        days => days <= POSSIBLE_DUPLICATE_DAYS && same_party(tx, stored) == Some(true),
    };
    let is = |tx: &Transaction, index: usize| {
        uses.get(&index) == Some(&1)
            && bookings.transaction(index).is_some_and(|stored| {
                stored.account_id == tx.account_id && covered(stored.booking_date) && agree(tx, stored)
            })
    };
    for &i in &in_overlap {
        let tx = &incoming[i];
        verdicts[i] = match others.near(&BookingKey::of(tx)).as_slice() {
            // From the first day on, only a booking near it may be one.
            [] if tx.booking_date >= overlap.start => None,
            [] if !tx.status.is_booked() => None,
            [index] if tx.status.is_booked() && is(tx, *index) => Some(Verdict::Matched(*index)),
            _ => Some(Verdict::Unmatched),
        };
    }
    verdicts
}
