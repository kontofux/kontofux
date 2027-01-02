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
//! the bank says it has. If one is missing (deleted, or unreadable), no new
//! entry is marked; those marked before still say what is left
//! ([`Database::possible_duplicate_of`]).

use std::collections::{HashMap, HashSet};

use super::also_reported::AlsoReported;
use crate::extras::{keys, ExactAmount};
use crate::{Database, Date, Money, Transaction, TransactionSource, POSSIBLE_DUPLICATE_DAYS};

/// What the payments of one booking have in common.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Batch<'a> {
    /// The account whose data brought them in.
    account: u64,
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
        let account = tx.provenance.origin_account_id.unwrap_or(tx.account_id);
        Some(Batch { account, source: tx.provenance.source, day: tx.booking_date, reference, count })
    }
}

/// The payments of one booking that are there, each with its index.
pub(crate) struct Payments<'a> {
    batch: Batch<'a>,
    of: Vec<(usize, &'a Transaction)>,
}

/// How payments fit a total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Fit {
    /// All are there and add up to it.
    Whole,
    /// It is the total the bank names for them, but they don't add up to it:
    /// one is missing, or was changed.
    Rest,
    /// Some are missing and the bank names no total: it may be theirs.
    Perhaps,
}

/// The booked ones of `transactions` that are a booking each, and the payments
/// of those of several. One alone that only names its batch may be either: a
/// total that differs from the batch's, e.g. by its fee, or the last payment.
pub(crate) fn sort_out<'a>(
    transactions: impl Iterator<Item = (usize, &'a Transaction)>,
) -> (Vec<(usize, &'a Transaction)>, Vec<Payments<'a>>) {
    let mut totals = Vec::new();
    let mut batches: HashMap<Batch<'a>, Vec<(usize, &'a Transaction)>> = HashMap::new();
    for (index, tx) in transactions.filter(|(_, tx)| tx.status.is_booked()) {
        match Batch::of(tx) {
            Some(batch) => batches.entry(batch).or_default().push((index, tx)),
            None => totals.push((index, tx)),
        }
    }
    let batches: Vec<Payments<'a>> = batches.into_iter().map(|(batch, of)| Payments { batch, of }).collect();
    totals.extend(batches.iter().filter_map(|payments| match (payments.batch.reference, payments.of.as_slice()) {
        (Reference::Batch(_), [only]) => Some(*only),
        _ => None,
    }));
    (totals, batches)
}

impl<'a> Payments<'a> {
    pub(crate) fn account(&self) -> u64 {
        self.batch.account
    }

    pub(crate) fn day(&self) -> Date {
        self.batch.day
    }

    pub(crate) fn transactions(&self) -> impl Iterator<Item = &'a Transaction> + '_ {
        self.of.iter().map(|(_, tx)| *tx)
    }

    /// Whether as many are there as the bank says it has, as far as it does.
    fn is_complete(&self) -> bool {
        self.batch.count.is_none_or(|count| usize::try_from(count) == Ok(self.of.len()))
    }

    /// Their sum; `None` for one that can't be had, which is no booking's
    /// amount.
    fn sum(&self) -> Option<Money> {
        let mut amounts = self.transactions().map(|tx| tx.amount);
        let first = amounts.next()?;
        amounts.try_fold(first, Money::checked_add).ok()
    }

    /// Whether `total` is the amount of their booking, or may be.
    pub(crate) fn fit(&self, total: Money) -> Option<Fit> {
        let sum = self.sum();
        if self.of.len() > 1 && self.is_complete() && sum == Some(total) {
            return Some(Fit::Whole);
        }
        let mut stated = self.transactions().filter_map(|tx| tx.extras.get(keys::BATCH_TOTAL)).peekable();
        if stated.peek().is_some() {
            let total = ExactAmount::of(total)?;
            return stated.any(|stated| stated == total).then_some(Fit::Rest);
        }
        let sum = sum.filter(|sum| !self.is_complete() && sum.currency() == total.currency())?;
        let more = match total.is_negative() {
            true => total.minor() < sum.minor() && sum.is_negative(),
            false => total.minor() > sum.minor() && !sum.is_negative(),
        };
        more.then_some(Fit::Perhaps)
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
        let (totals, batches) = sort_out(transactions);
        for (index, tx) in totals {
            booked.totals.entry(tx.amount).or_default().push((tx.booking_date, index));
        }
        for payments in batches.iter().filter(|payments| payments.of.len() > 1 && payments.is_complete()) {
            let Some(sum) = payments.sum() else { continue };
            let indices = payments.of.iter().map(|(index, _)| *index).collect();
            booked.batches.entry(sum).or_default().push((payments.batch.day, indices));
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
    /// Unless the payments are `whole`, they no longer add up to it: then only
    /// the total has all of the money.
    Total { amount: Money, day: Date, whole: bool },
    /// It is one payment of a booking of which others are missing, and the
    /// account may also have that as one total: the bank doesn't name its
    /// amount.
    PerhapsTotal,
    /// It is the total of a booking whose payments the account also has, so
    /// many. Unless they are `whole`, they don't add up to it, or may be those
    /// of another.
    Payments { count: usize, whole: bool },
    /// Nothing: what looks the same stands for another booking of the same
    /// bank connection, which has reported both.
    BothReported,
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
    // One that stands for another booking of the connection is none that this
    // one is: deleting either would lose a payment.
    let may_be = |other: &Transaction| other_source(other) && !both_reported(tx, other);

    let near = booked.clone().filter(|other| other.account_id == tx.account_id);
    let near = sort_out(near.filter(|other| is_near(other.booking_date, tx.booking_date)).enumerate());
    // Also a booking in the account one of the two was moved away from.
    let accounts = |tx: &Transaction| [Some(tx.account_id), tx.provenance.origin_account_id];
    let of_account = |other: &Transaction| accounts(other).iter().flatten().any(|id| accounts(tx).contains(&Some(*id)));
    let looks_the_same = |other: &Transaction| {
        let on_value_date = other.value_date == Some(tx.booking_date) || tx.value_date == Some(other.booking_date);
        other.amount == tx.amount && (on_value_date || is_near(other.booking_date, tx.booking_date))
    };
    let like: Vec<&Transaction> = booked.filter(|other| of_account(other) && looks_the_same(other)).collect();

    let batched = batched_version(tx, &near, may_be);
    match batched {
        Some((Fit::Whole | Fit::Rest, version)) => version,
        _ if like.iter().any(|other| may_be(other)) => PossibleDuplicateOf::Booking,
        Some((Fit::Perhaps, version)) => version,
        None if like.iter().any(|other| other_source(other)) => PossibleDuplicateOf::BothReported,
        None => match batched_version(tx, &near, other_source) {
            Some((Fit::Whole | Fit::Rest, _)) => PossibleDuplicateOf::BothReported,
            _ => PossibleDuplicateOf::Gone,
        },
    }
}

/// Whether a bank connection has reported both: one of them is its, and it
/// reports another booking of its own as the other one.
fn both_reported(one: &Transaction, other: &Transaction) -> bool {
    let stands_for_one_of =
        |tx: &Transaction, source| AlsoReported::noted_on(tx).is_some_and(|reported| reported.source() == source);
    stands_for_one_of(one, other.provenance.source) || stands_for_one_of(other, one.provenance.source)
}

/// The total of the booking that `tx` is a payment of, or the payments of the
/// one it is the total of, among the `totals` and `batches` near it that
/// `may_be` it, and how they fit: the nearest, of payments the best.
fn batched_version(
    tx: &Transaction,
    (totals, batches): &(Vec<(usize, &Transaction)>, Vec<Payments<'_>>),
    may_be: impl Fn(&Transaction) -> bool,
) -> Option<(Fit, PossibleDuplicateOf)> {
    let days_away = |day: Date| tx.booking_date.days_until(day).abs();
    let is_total = totals.iter().any(|(_, total)| total.id == tx.id);
    let payments = batches.iter().filter(|payments| is_total && payments.transactions().all(&may_be));
    let payments = payments.filter_map(|payments| Some((payments.fit(tx.amount)?, payments)));
    let first = |payments: &Payments<'_>| payments.transactions().map(|tx| tx.id).min();
    if let Some((fit, payments)) = payments.min_by_key(|(fit, of)| (*fit, days_away(of.day()), first(of))) {
        let count = payments.of.len();
        return Some((fit, PossibleDuplicateOf::Payments { count, whole: fit == Fit::Whole }));
    }
    let own = batches.iter().find(|payments| payments.transactions().any(|payment| payment.id == tx.id))?;
    let totals = totals.iter().filter(|(_, total)| may_be(total));
    let totals = totals.filter_map(|(_, total)| Some((own.fit(total.amount)?, total)));
    let (fit, total) = totals.min_by_key(|(_, total)| (days_away(total.booking_date), total.id))?;
    let version = match fit {
        Fit::Perhaps => PossibleDuplicateOf::PerhapsTotal,
        _ => PossibleDuplicateOf::Total { amount: total.amount, day: total.booking_date, whole: fit == Fit::Whole },
    };
    Some((fit, version))
}

/// The accounts, totals and days of the collective bookings from bank syncs
/// whose payments the user deleted, all or some of them. Only those whose
/// payments Kontofux numbered by the booking's reference (`reference#2`):
/// nothing else is known of a deleted payment's booking.
pub(crate) fn deleted_totals(database: &Database) -> Vec<(u64, Money, Date)> {
    let from_bank = |source| matches!(source, TransactionSource::BankSync { .. });
    let mut payments: HashMap<(u64, TransactionSource, Date, &str), Vec<Money>> = HashMap::new();
    for deleted in database.dismissed_bookings.iter().filter(|deleted| deleted.booked && from_bank(deleted.source)) {
        if let Some(booking) = deleted.bank_ref.as_deref().and_then(numbered) {
            let key = (deleted.account_id, deleted.source, deleted.booking_date, booking);
            payments.entry(key).or_default().push(deleted.amount);
        }
    }
    if payments.is_empty() {
        return Vec::new();
    }
    for tx in database.transactions.iter().filter(|tx| tx.status.is_booked() && from_bank(tx.provenance.source)) {
        if let Some(Batch { account, source, day, reference: Reference::Booking(booking), .. }) = Batch::of(tx) {
            if let Some(deleted) = payments.get_mut(&(account, source, day, booking)) {
                deleted.push(tx.amount);
            }
        }
    }
    let total = |((account, _, day, _), amounts): (_, Vec<Money>)| {
        let (first, rest) = amounts.split_first()?;
        let sum = rest.iter().try_fold(*first, |sum, amount| sum.checked_add(*amount)).ok()?;
        Some((account, sum, day))
    };
    payments.into_iter().filter_map(total).collect()
}
