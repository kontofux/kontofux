/* sync/batches.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Bookings of several payments (a collective transfer, a direct debit run)
//! that one source reports as their total and another payment by payment. No
//! rule for duplicates recognises them, as all compare equal amounts, so the
//! account has the money twice. The new entries are marked as possible
//! duplicates (`keys::POSSIBLE_DUPLICATE`), each payment or the total,
//! whichever comes second; none is ever left out for it.
//!
//! Only the payments of one booking are added up, never any entries that
//! happen to give the amount: those of one source and day that name the same
//! booking by its reference, else the same batch of payments, and as many as
//! the bank says it has. If one is missing (deleted, or unreadable), nothing
//! is said.

use std::collections::{HashMap, HashSet};

use crate::extras::keys;
use crate::{Database, Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// What the payments of one booking have in common.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Batch<'a> {
    source: TransactionSource,
    day: Date,
    reference: Reference<'a>,
    /// How many payments the bank says it has; `None` for those stored
    /// before Kontofux kept that.
    count: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Reference<'a> {
    /// The bank's of the booking.
    Booking(&'a str),
    /// That of the batch, where the bank gives the booking none.
    Batch(&'a str),
}

impl<'a> Batch<'a> {
    /// The booking `tx` is one payment of, as far as it says so.
    fn of(tx: &'a Transaction) -> Option<Self> {
        let count = tx.extras.get(keys::BATCH_COUNT);
        let own = || tx.provenance.bank_ref.as_deref().and_then(numbered);
        let reference = match tx.extras.text(keys::BOOKING_REFERENCE).or_else(own) {
            Some(reference) => Reference::Booking(reference),
            // A total names its batch as well, but seldom another amount for it.
            None if count.is_some() && tx.extras.get(keys::BATCH_TOTAL).is_some() => {
                Reference::Batch(tx.batch_reference.as_deref()?)
            }
            None => return None,
        };
        Some(Batch { source: tx.provenance.source, day: tx.booking_date, reference, count })
    }
}

/// The reference of the booking, if `reference` is one Kontofux numbered a
/// payment of it with (`reference#2`).
fn numbered(reference: &str) -> Option<&str> {
    let (booking, number) = reference.rsplit_once('#')?;
    (!booking.is_empty() && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(booking)
}

/// Bookings that are one transaction, and those whose payments are all there,
/// by their amounts.
#[derive(Default)]
struct Booked {
    totals: HashMap<Money, Vec<(Date, usize)>>,
    batches: HashMap<Money, Vec<(Date, Vec<usize>)>>,
}

impl Booked {
    fn of<'a>(transactions: impl Iterator<Item = (usize, &'a Transaction)>) -> Self {
        let mut booked = Self::default();
        let mut payments: HashMap<Batch<'_>, Vec<(usize, Money)>> = HashMap::new();
        for (index, tx) in transactions.filter(|(_, tx)| tx.status.is_booked()) {
            match Batch::of(tx) {
                Some(batch) => payments.entry(batch).or_default().push((index, tx.amount)),
                None => booked.totals.entry(tx.amount).or_default().push((tx.booking_date, index)),
            }
        }
        for (batch, payments) in payments {
            let complete = batch.count.is_none_or(|count| usize::try_from(count) == Ok(payments.len()));
            if let (Reference::Batch(_), [(index, amount)]) = (batch.reference, payments.as_slice()) {
                // A total that differs from the batch's, e.g. by its fee.
                booked.totals.entry(*amount).or_default().push((batch.day, *index));
                continue;
            }
            let mut amounts = payments.iter().map(|(_, amount)| *amount);
            let Some(first) = amounts.next().filter(|_| complete && payments.len() > 1) else { continue };
            // A sum that can't be had is no booking's amount.
            let Ok(sum) = amounts.try_fold(first, Money::checked_add) else { continue };
            let indices = payments.into_iter().map(|(index, _)| index).collect();
            booked.batches.entry(sum).or_default().push((batch.day, indices));
        }
        booked
    }
}

fn is_near(a: Date, b: Date) -> bool {
    a.days_until(b).abs() <= POSSIBLE_DUPLICATE_DAYS
}

/// The entries of `incoming` that the account may have already as the total
/// of their booking, or as its payments, among `others`: the transactions
/// from other sources, by their indices. `is_free` says whether no entry is
/// known to be one of those.
pub(super) fn twice<'a>(
    others: impl Iterator<Item = (usize, &'a Transaction)>,
    incoming: &[Transaction],
    is_free: impl Fn(usize) -> bool,
) -> HashSet<usize> {
    let mut found = HashSet::new();
    let new = Booked::of(incoming.iter().enumerate());
    let stored = Booked::of(others);
    for (sum, batches) in &new.batches {
        let totals = stored.totals.get(sum).map(Vec::as_slice).unwrap_or_default();
        for (day, payments) in batches {
            if totals.iter().any(|(booked, index)| is_near(*booked, *day) && is_free(*index)) {
                found.extend(payments);
            }
        }
    }
    for (sum, batches) in &stored.batches {
        for (day, entry) in new.totals.get(sum).into_iter().flatten() {
            let is_it = |payments: &[usize]| payments.iter().any(|index| is_free(*index));
            if batches.iter().any(|(booked, payments)| is_near(*booked, *day) && is_it(payments)) {
                found.insert(*entry);
            }
        }
    }
    found
}

/// What a transaction marked as a possible duplicate may be there twice as,
/// by what the account has now ([`Database::possible_duplicate_of`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PossibleDuplicateOf {
    /// Another booking that looks the same.
    Booking,
    /// It is one payment of a booking the account also has as one total.
    Total { amount: Money, day: Date },
    /// It is the total of a booking whose payments the account also has, so
    /// many.
    Payments { count: usize },
    /// None of these is there (any more): nothing is to be deleted for it.
    Gone,
}

impl Database {
    /// What `tx` may be there twice as; `None` if it isn't marked as a
    /// possible duplicate. Worked out by the rules the marks come from.
    pub fn possible_duplicate_of(&self, tx: &Transaction) -> Option<PossibleDuplicateOf> {
        tx.extras
            .has(keys::POSSIBLE_DUPLICATE)
            .then(|| other_version(tx, self.transactions.iter().filter(|other| other.status.is_booked())))
    }
}

/// What `tx` may be there twice as among the `booked` transactions.
fn other_version<'a>(tx: &Transaction, booked: impl Iterator<Item = &'a Transaction> + Clone) -> PossibleDuplicateOf {
    // An entry made by hand is no other source for a sync, only for a file.
    let from_bank = matches!(tx.provenance.source, TransactionSource::BankSync { .. });
    let other_source = |other: &Transaction| {
        let source = other.provenance.source;
        source != tx.provenance.source && !(from_bank && source == TransactionSource::Manual)
    };
    let near = booked.clone().filter(|other| other.account_id == tx.account_id);
    let near: Vec<&Transaction> = near.filter(|other| is_near(other.booking_date, tx.booking_date)).collect();
    let version =
        near.iter().position(|other| other.id == tx.id).and_then(|own| batched_version(&near, own, other_source));
    version.unwrap_or_else(|| {
        // Also a booking in the account one of the two was moved away from.
        let accounts = |tx: &Transaction| [Some(tx.account_id), tx.provenance.origin_account_id];
        let of_account =
            |other: &Transaction| accounts(other).iter().flatten().any(|id| accounts(tx).contains(&Some(*id)));
        let looks_the_same = |other: &Transaction| {
            let on_value_date = other.value_date == Some(tx.booking_date) || tx.value_date == Some(other.booking_date);
            other.amount == tx.amount && (on_value_date || is_near(other.booking_date, tx.booking_date))
        };
        match booked.into_iter().any(|other| of_account(other) && other_source(other) && looks_the_same(other)) {
            true => PossibleDuplicateOf::Booking,
            false => PossibleDuplicateOf::Gone,
        }
    })
}

/// The total of the booking that the one at `own` among the transactions
/// `near` it is a payment of, or the payments of the one it is the total of,
/// from an `other_source`.
fn batched_version(
    near: &[&Transaction],
    own: usize,
    other_source: impl Fn(&Transaction) -> bool,
) -> Option<PossibleDuplicateOf> {
    let days_away = |day: Date| near[own].booking_date.days_until(day).abs();
    let Booked { totals, batches } = Booked::of(near.iter().copied().enumerate());
    let amount = near[own].amount;
    if totals.get(&amount).is_some_and(|totals| totals.iter().any(|(_, index)| *index == own)) {
        let of_others = |(_, payments): &&(Date, Vec<usize>)| payments.iter().all(|&index| other_source(near[index]));
        let batches = batches.get(&amount)?.iter().filter(of_others);
        let (_, payments) = batches.min_by_key(|(day, payments)| (days_away(*day), payments.first().copied()))?;
        return Some(PossibleDuplicateOf::Payments { count: payments.len() });
    }
    let of_own = |batches: &[(Date, Vec<usize>)]| batches.iter().any(|(_, payments)| payments.contains(&own));
    let (sum, _) = batches.iter().find(|(_, batches)| of_own(batches))?;
    let totals = totals.get(sum)?.iter().filter(|(_, index)| other_source(near[*index]));
    let (day, _) = totals.min_by_key(|(day, index)| (days_away(*day), *index))?;
    Some(PossibleDuplicateOf::Total { amount: *sum, day: *day })
}
