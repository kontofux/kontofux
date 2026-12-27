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
//! booking at most [`POSSIBLE_DUPLICATE_DAYS`] days away, with the same
//! booking date or a similar counterparty (what an import calls a strong
//! pair), which no other booked entry of the whole batch (also those left
//! out before the overlap, and those after it) is that close to, whose days
//! around it the batch covers completely; pending entries of the batch claim
//! too (the booking they will be). A new pending entry with such a booking
//! near it is marked: until it is booked, it may be that one twice.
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
use crate::import::duplicates::similar_parties;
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
    /// The overlap ends before this day.
    pub(crate) until: Date,
    /// The new source.
    pub(crate) source: TransactionSource,
    /// The days the batch reports completely; `None` for an incomplete
    /// report, which can't show that no other entry is a booking.
    pub(crate) range: Option<(Date, Date)>,
    /// The booked entries of the batch left out before the overlap: they
    /// may be the bookings near its start too.
    pub(crate) left_out: Vec<(Date, Money)>,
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
    let in_overlap: Vec<usize> = (0..incoming.len())
        .filter(|&i| {
            let tx = &incoming[i];
            entries[i] == Entry::New && tx.booking_date >= overlap.from && tx.booking_date < overlap.until
        })
        .collect();
    if in_overlap.is_empty() {
        return verdicts;
    }
    // The bookings an entry may be, by amount and then date.
    let mut by_amount: HashMap<Money, Vec<(Date, usize)>> = HashMap::new();
    for (index, tx) in &bookings.stored {
        if overlap.compares(tx) && !recognised.contains(index) {
            by_amount.entry(tx.amount).or_default().push((tx.booking_date, *index));
        }
    }
    for list in by_amount.values_mut() {
        list.sort_unstable();
    }
    let (near_from, near_until) =
        (overlap.from.add_days(-POSSIBLE_DUPLICATE_DAYS), overlap.until.add_days(POSSIBLE_DUPLICATE_DAYS));
    let left_over = by_amount.values().flatten().any(|(day, _)| *day >= near_from && *day < near_until);
    if !left_over {
        return verdicts;
    }
    let near = |day: Date, amount: Money| -> Vec<(Date, usize)> {
        let Some(list) = by_amount.get(&amount) else {
            return Vec::new();
        };
        let (first, last) = (day.add_days(-POSSIBLE_DUPLICATE_DAYS), day.add_days(POSSIBLE_DUPLICATE_DAYS));
        let start = list.partition_point(|(booked, _)| *booked < first);
        list[start..].iter().take_while(|(booked, _)| *booked <= last).copied().collect()
    };
    // Every entry of the batch may be the booking near it, also a pending
    // one (the booking it will be).
    let claimants = incoming.iter().map(|tx| (tx.booking_date, tx.amount)).chain(overlap.left_out.iter().copied());
    let mut uses: HashMap<usize, usize> = HashMap::new();
    for (day, amount) in claimants {
        for (_, index) in near(day, amount) {
            *uses.entry(index).or_default() += 1;
        }
    }
    let covered = |booked: Date| {
        overlap.range.is_some_and(|(from, to)| {
            booked.add_days(-POSSIBLE_DUPLICATE_DAYS) >= from && booked.add_days(POSSIBLE_DUPLICATE_DAYS) <= to
        })
    };
    // As sure as an import is where it proposes to leave an entry out.
    let strong = |tx: &Transaction, index: usize| {
        let same = |stored: &Transaction| tx.booking_date == stored.booking_date || similar_parties(tx, stored);
        bookings.transaction(index).is_some_and(same)
    };
    for &i in &in_overlap {
        let tx = &incoming[i];
        let found = near(tx.booking_date, tx.amount);
        verdicts[i] = match found.as_slice() {
            // From the first day on, only a booking near it may be one.
            [] if tx.booking_date >= overlap.start => None,
            [] if !tx.status.is_booked() => None,
            _ if !tx.status.is_booked() => Some(Verdict::Unmatched),
            [(booked, index)] if uses.get(index) == Some(&1) && covered(*booked) && strong(tx, *index) => {
                Some(Verdict::Matched(*index))
            }
            _ => Some(Verdict::Unmatched),
        };
    }
    verdicts
}
