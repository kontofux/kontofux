/* sync/overlap.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The source overlap: the days just before a new source took an account
//! over (`AccountLink::source_start`, see `crate::bank_link::switch`). Its
//! booked entries the usual rules (and the cross-source keys among them)
//! don't recognise may still be bookings the account has from its earlier
//! source, whose texts differ: an entry of the same amount as exactly one
//! such booking at most [`POSSIBLE_DUPLICATE_DAYS`] days away, which no
//! other entry of the overlap is that close to, is that booking and is
//! left out. Every other one is stored and marked as a possible duplicate
//! (`keys::POSSIBLE_DUPLICATE`): a visible duplicate is better than a lost
//! booking (card payments are often booked days later, with an earlier
//! date). Where no booking of another source in or near the overlap is
//! left over, none can be a duplicate: they are stored unmarked (an
//! earlier source that never fetched anything, or one whose every booking
//! an entry is). So is a booking that succeeds a pending entry of the
//! earlier source (`crate::sync`): that source hadn't booked it.

use std::collections::{HashMap, HashSet};

use super::recognise::{Bookings, Entry};
use crate::{Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// The days of a merge that overlap with an account's earlier source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Overlap {
    /// The first day of the overlap.
    pub(crate) from: Date,
    /// The day the new source took over: the overlap ends before it.
    pub(crate) until: Date,
    /// The new source.
    pub(crate) source: TransactionSource,
}

/// What becomes of an entry in the overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// It is a booking the account has from another source: left out.
    Matched,
    /// It may be one: stored, and marked.
    Unmatched,
}

/// For each entry of `incoming`, what becomes of it in the `overlap`:
/// `None` for one outside it, or not new (`entries`), or pending. Only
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
            entries[i] == Entry::New
                && tx.status.is_booked()
                && tx.booking_date >= overlap.from
                && tx.booking_date < overlap.until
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
    let candidates: Vec<Vec<usize>> = in_overlap
        .iter()
        .map(|&i| {
            let tx = &incoming[i];
            let Some(list) = by_amount.get(&tx.amount) else {
                return Vec::new();
            };
            let (first, last) =
                (tx.booking_date.add_days(-POSSIBLE_DUPLICATE_DAYS), tx.booking_date.add_days(POSSIBLE_DUPLICATE_DAYS));
            let start = list.partition_point(|(day, _)| *day < first);
            list[start..].iter().take_while(|(day, _)| *day <= last).map(|(_, index)| *index).collect()
        })
        .collect();
    let mut uses: HashMap<usize, usize> = HashMap::new();
    for index in candidates.iter().flatten() {
        *uses.entry(*index).or_default() += 1;
    }
    for (&i, found) in in_overlap.iter().zip(&candidates) {
        let one_to_one = matches!(found.as_slice(), [index] if uses.get(index) == Some(&1));
        verdicts[i] = Some(if one_to_one { Verdict::Matched } else { Verdict::Unmatched });
    }
    verdicts
}
