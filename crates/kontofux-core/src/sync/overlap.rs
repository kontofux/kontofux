/* sync/overlap.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The source overlap: the days around the one a new source took an
//! account over (`AccountLink::source_start`, see `crate::bank_link::switch`),
//! from [`crate::SOURCE_OVERLAP_DAYS`] before it to
//! [`POSSIBLE_DUPLICATE_DAYS`] after. Its booked entries the usual rules
//! (and the cross-source keys among them) don't recognise may still be
//! bookings the account has from its earlier source, whose texts differ.
//!
//! When in doubt, an entry is kept and marked as a possible duplicate
//! (`keys::POSSIBLE_DUPLICATE`): a visible duplicate is better than a lost
//! booking (card payments are often booked days later, with an earlier
//! date). Only an entry that is sure to be such a booking is matched (and
//! left out, see `crate::sync`): of the same amount as exactly one such
//! booking at most [`POSSIBLE_DUPLICATE_DAYS`] days away, which no other
//! booked entry of the whole batch (also those left out before the
//! overlap, and those after it) is that close to, whose days around it the
//! batch covers completely; pending entries of the batch claim too (the
//! booking they will be). A matched entry that succeeds a pending entry of
//! an earlier source is that one's booking and kept; one that succeeds the
//! new source's own pending entry goes with it, and the booking gets that
//! entry's user data (`crate::sync`). A new pending entry with such a
//! booking near it is marked: until it is booked, it may be that one twice.
//!
//! That a match needs those days is why the syncs read more of them before
//! the overlap than they keep (`Database::reads_bookings_from`), and why the
//! copy of a booking of the last days before a sync is stored and marked. A
//! match is noted on the booking, and the entry recognised by that from then
//! on (`super::also_reported`): judged again, it could turn out otherwise
//! once more is read.
//!
//! Where no booking of another source in or near the overlap is left over,
//! none can be a duplicate: entries are stored unmarked (an earlier source
//! that never fetched anything, or one whose every booking an entry is).
//! So is an entry from the new source's first day on with no such booking
//! near it (the earlier source ended the day before), and one that
//! succeeds a pending entry of the earlier source: that source hadn't
//! booked it.

use std::collections::{HashMap, HashSet};

use super::recognise::{Bookings, Entry};
use crate::{Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// The days of a merge that overlap with an account's earlier source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Overlap {
    /// The first day of the overlap.
    pub(crate) from: Date,
    /// The day the new source took over.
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
/// one twice), else `None`. Only
/// booked transactions among `bookings` from another source than the new
/// one (not entered by hand) that no entry is (`recognised`) count.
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
        let other_source = tx.provenance.source != overlap.source && tx.provenance.source != TransactionSource::Manual;
        if tx.status.is_booked() && other_source && !recognised.contains(index) {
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
    for &i in &in_overlap {
        let tx = &incoming[i];
        let found = near(tx.booking_date, tx.amount);
        verdicts[i] = match found.as_slice() {
            // From the first day on, only a booking near it may be one.
            [] if tx.booking_date >= overlap.start => None,
            [] if !tx.status.is_booked() => None,
            _ if !tx.status.is_booked() => Some(Verdict::Unmatched),
            [(booked, index)] if uses.get(index) == Some(&1) && covered(*booked) => Some(Verdict::Matched(*index)),
            _ => Some(Verdict::Unmatched),
        };
    }
    verdicts
}
