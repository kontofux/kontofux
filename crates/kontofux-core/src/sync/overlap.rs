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
//!   other way round the import asks the user (`crate::import::duplicates`);
//! - where an account was linked anew, in every sync also with the bookings of
//!   its earlier connections, and in every account with those the user moved
//!   into it from another one. An entry near one of these is only marked.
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
//!
//! Payments of one amount to the same payee every day or two (the bakery, the
//! bus) are near each other, so none is the only one. They are paired one to
//! one ([`pair_equal`]): which is which doesn't matter among equal ones, only
//! that no booking stands for two entries, so what the bank has more of stays
//! and is marked.
//!
//! A booking that may be there twice itself ([`may_be_there_twice`]) stands
//! for no entry: those near it are kept and marked, where the days around it
//! were read. Else a payment of the bank would be left out for the duplicate of
//! another one, and lost once the user deletes that.
//!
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
use crate::extras::keys;
use crate::import::duplicates::{same_party, BookingKey};
use crate::{Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// Whose bookings entries are compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Others {
    /// Every other source's: the new one just took the account over.
    EarlierSource,
    /// Those of statement files.
    Files,
    /// Those of statement files and of earlier connections, for an account
    /// that was linked to this one anew instead of switched to it. Nothing
    /// stored says that an earlier connection's account at the bank was the
    /// same one, so its bookings only mark.
    FilesAndConnections,
}

/// The days of a merge that overlap with other sources of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Overlap {
    pub(crate) account_id: u64,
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
    pub(super) fn compares(&self, tx: &Transaction) -> bool {
        let other = match (self.others, tx.provenance.source) {
            (_, TransactionSource::Manual) => false,
            _ if self.moved_in(tx) => true,
            (Others::EarlierSource | Others::FilesAndConnections, source) => source != self.source,
            (Others::Files, source) => matches!(source, TransactionSource::FileImport(_)),
        };
        other && tx.status.is_booked()
    }

    /// Whether another account's data brought `tx` in, and the user moved it
    /// into this one.
    fn moved_in(&self, tx: &Transaction) -> bool {
        tx.account_id == self.account_id && tx.provenance.origin_account_id.is_some_and(|id| id != self.account_id)
    }

    /// Whether an entry may be left out as the booking `tx`; else it is only
    /// marked: one the user moved in may be the other account's own, like one
    /// moved away this one's.
    fn leaves_out(&self, tx: &Transaction) -> bool {
        if tx.account_id != self.account_id || self.moved_in(tx) {
            return false;
        }
        match self.others {
            Others::EarlierSource => true,
            Others::Files | Others::FilesAndConnections => {
                matches!(tx.provenance.source, TransactionSource::FileImport(_))
            }
        }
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

impl Verdict {
    /// The booking the entry is.
    pub(super) fn matched(&self) -> Option<usize> {
        match self {
            Verdict::Matched(index) => Some(*index),
            Verdict::Unmatched => None,
        }
    }
}

/// For each entry of `incoming`, what becomes of it in the `overlap`, by the
/// `bookings` the account's data brought in and those moved into it:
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
    let of_others = bookings.stored.iter().copied().filter(|(_, tx)| overlap.compares(tx));
    let of_others: Vec<(usize, &Transaction)> = of_others.collect();
    let doubtful = may_be_there_twice(&of_others);
    let is_open = |(index, _): &(usize, &Transaction)| !recognised.contains(index);
    let compared: Vec<(usize, &Transaction)> = of_others.into_iter().filter(is_open).collect();
    // Whether the other sources have a booking left that an entry may be.
    let from = overlap.from.add_days(-POSSIBLE_DUPLICATE_DAYS);
    let left_over = compared.iter().any(|(_, tx)| !overlap.moved_in(tx) && tx.booking_date >= from);
    if !left_over && !compared.iter().any(|(_, tx)| overlap.moved_in(tx)) {
        return verdicts;
    }
    let others = NearBookings::of(compared.into_iter());
    // Every entry of the batch may be the booking near it, also a pending
    // one (the booking it will be).
    let mut claims = Claims::default();
    for (i, tx) in incoming.iter().enumerate() {
        let near = others.near(&BookingKey::of(tx));
        // Near by its value date alone, it is no equal one.
        let days_apart = |index: &usize| {
            let stored = bookings.transaction(*index)?;
            Some(stored.booking_date.days_until(tx.booking_date).abs())
        };
        let free = entries[i] == Entry::New
            && tx.status.is_booked()
            && tx.booking_date >= overlap.from
            && near.iter().all(|index| days_apart(index).is_some_and(|days| days <= POSSIBLE_DUPLICATE_DAYS));
        claims.add(i, &near, free.then_some(tx.counterparty.as_str()));
    }
    for key in &overlap.left_out {
        claims.add(usize::MAX, &others.near(key), None);
    }
    let covered = |booked: Date| {
        overlap.range.is_some_and(|(from, to)| {
            booked.add_days(-POSSIBLE_DUPLICATE_DAYS) >= from && booked.add_days(POSSIBLE_DUPLICATE_DAYS) <= to
        })
    };
    // Whether an entry can be left out as a booking: the days around that one
    // were read, too, and it is no duplicate itself.
    let usable = |index: usize| {
        let can_be = |stored: &Transaction| overlap.leaves_out(stored) && covered(stored.booking_date);
        !doubtful.contains(&index) && bookings.transaction(index).is_some_and(can_be)
    };
    let mut equal = Vec::new();
    for &i in &in_overlap {
        let tx = &incoming[i];
        verdicts[i] = match others.near(&BookingKey::of(tx)).as_slice() {
            // From the first day on, only a booking near it may be one.
            [] if tx.booking_date >= overlap.start => None,
            [] if !tx.status.is_booked() || !left_over => None,
            [index] if tx.status.is_booked() && claims.of(*index) == 1 => {
                let is = usable(*index) && bookings.transaction(*index).is_some_and(|stored| agree(tx, stored));
                Some(if is { Verdict::Matched(*index) } else { Verdict::Unmatched })
            }
            near => {
                if let Some(payee) = claims.payee(i).filter(|_| near.len() <= EQUAL_LIMIT) {
                    equal.push(EqualEntry { entry: i, payee, near: near.to_vec() });
                }
                Some(Verdict::Unmatched)
            }
        };
    }
    for (entry, index) in pair_equal(equal, bookings, incoming, &claims, &usable, &covered) {
        verdicts[entry] = Some(Verdict::Matched(index));
    }
    verdicts
}

/// Those of `bookings` that may be another one of them: marked as a possible
/// duplicate, or near one of their amount that another source or another
/// import brought (the user may have imported it on purpose, so unmarked).
/// Such a one stands for no entry: the payment it may be is there already, and
/// an entry left out for it would be lost once the user deletes it.
fn may_be_there_twice(bookings: &[(usize, &Transaction)]) -> HashSet<usize> {
    let marked = |(_, tx): &&(usize, &Transaction)| tx.extras.has(keys::POSSIBLE_DUPLICATE);
    let mut doubtful: HashSet<usize> = bookings.iter().filter(marked).map(|(index, _)| *index).collect();
    let origin = |tx: &Transaction| {
        let import = tx.provenance.import_batch.as_ref().map(|import| import.batch);
        (tx.provenance.source, import)
    };
    let near = NearBookings::of(bookings.iter().enumerate().map(|(position, (_, tx))| (position, *tx)));
    for (index, tx) in bookings {
        let is_another = |position: &usize| origin(bookings[*position].1) != origin(tx);
        if near.near(&BookingKey::of(tx)).iter().any(is_another) {
            doubtful.insert(*index);
        }
    }
    doubtful
}

/// Whether nothing speaks against `tx` being the booking `stored`, and
/// enough for it: the same day and not two names, or days apart the same one.
fn agree(tx: &Transaction, stored: &Transaction) -> bool {
    match tx.booking_date.days_until(stored.booking_date).abs() {
        0 => same_party(tx, stored) != Some(false),
        days => days <= POSSIBLE_DUPLICATE_DAYS && same_party(tx, stored) == Some(true),
    }
}

/// Near how many bookings an entry may be to be paired with one of them
/// ([`pair_equal`]): more of an amount within a week aren't a habit. Bounds
/// only the cost of the pairing, not that of finding the bookings near an
/// entry.
const EQUAL_LIMIT: usize = 64;

/// The entries of a batch near each booking.
#[derive(Default)]
struct Claims {
    of_booking: HashMap<usize, Claim>,
    /// The names in full of the payees of those entries, numbered.
    payees: HashMap<String, usize>,
    /// The payee of each that names one and may be one of equal payments.
    of_entry: HashMap<usize, usize>,
}

/// The entries near one booking.
struct Claim {
    entries: usize,
    /// The payee of all of them, if they name the same one and each may be
    /// one of equal payments.
    payee: Option<usize>,
}

impl Claims {
    /// Adds `entry`, which is near the bookings `near`; `payee` is whom it
    /// names if it may be one of equal payments.
    fn add(&mut self, entry: usize, near: &[usize], payee: Option<&str>) {
        if near.is_empty() {
            return;
        }
        let name = payee.map(|name| name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase());
        let payee = name.filter(|name| !name.is_empty()).map(|name| {
            let next = self.payees.len();
            *self.payees.entry(name).or_insert(next)
        });
        if let Some(payee) = payee {
            self.of_entry.insert(entry, payee);
        }
        for &index in near {
            let claim = self.of_booking.entry(index).or_insert(Claim { entries: 0, payee });
            claim.entries += 1;
            claim.payee = claim.payee.filter(|_| claim.payee == payee);
        }
    }

    /// How many entries are near the booking `index`.
    fn of(&self, index: usize) -> usize {
        self.of_booking.get(&index).map_or(0, |claim| claim.entries)
    }

    fn payee(&self, entry: usize) -> Option<usize> {
        self.of_entry.get(&entry).copied()
    }

    /// Whether every entry near the booking `index` is a new payment to
    /// `payee`.
    fn all_to(&self, index: usize, payee: usize) -> bool {
        self.of_booking.get(&index).is_some_and(|claim| claim.payee == Some(payee))
    }
}

/// A new booked entry that isn't the only one near the only booking near it.
struct EqualEntry {
    /// Its index in the batch.
    entry: usize,
    payee: usize,
    /// The bookings near it.
    near: Vec<usize>,
}

/// Pairs equal payments, those of one amount to a payee the bank names the
/// same each time, with the bookings near them, one to one: first those of
/// the same day, then in the order of their days. The entry and the booking
/// of each pair.
///
/// A booking is paired only if its copy must be among the equal ones: the
/// batch reported the days around it (`usable`), and every entry near it is a
/// new payment to that payee, near it by its booking date. So there are never fewer payments than the bank
/// has: each booking stands for one entry, and the entries beyond the
/// bookings stay. An entry isn't paired if a booking near it is left over
/// although the days around it were read (`covered`), also one that names
/// somebody else: then the bank has fewer than the account, and which one it
/// lacks isn't clear.
fn pair_equal(
    mut equal: Vec<EqualEntry>,
    bookings: &Bookings<'_>,
    incoming: &[Transaction],
    claims: &Claims,
    usable: &impl Fn(usize) -> bool,
    covered: &impl Fn(Date) -> bool,
) -> Vec<(usize, usize)> {
    let day = |index: usize| bookings.transaction(index).map(|stored| stored.booking_date);
    for one in &mut equal {
        one.near.sort_by_key(|&index| (day(index), index));
    }
    equal.sort_by_key(|one| (incoming[one.entry].booking_date, one.entry));
    let mut taken = HashSet::new();
    let mut pairs: Vec<Option<usize>> = vec![None; equal.len()];
    for same_day in [true, false] {
        for (one, pair) in equal.iter().zip(&mut pairs).filter(|(_, pair)| pair.is_none()) {
            let tx = &incoming[one.entry];
            *pair = one.near.iter().copied().find(|&index| {
                (!same_day || day(index) == Some(tx.booking_date))
                    && !taken.contains(&index)
                    && claims.all_to(index, one.payee)
                    && usable(index)
                    && bookings.transaction(index).is_some_and(|stored| agree(tx, stored))
            });
            taken.extend(*pair);
        }
    }
    let left_over = |index: &usize| !taken.contains(index) && day(*index).is_some_and(covered);
    let sure = equal.iter().zip(pairs).filter(|(one, _)| !one.near.iter().any(left_over));
    sure.filter_map(|(one, pair)| Some((one.entry, pair?))).collect()
}
