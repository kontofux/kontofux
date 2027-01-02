/* suggested.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Payments that may continue a recurring payment whose own one is missing: a
// contract that became much dearer, or got another mandate or IBAN. Kontofux
// asks, it never decides: "Yes" is "Belongs To" (`belongs`) with what that
// proposes, "No" is kept (`RejectedContinuation`).

use std::collections::{HashMap, HashSet};

use super::{
    is_half_to_double, same_series, Analysis, Copies, Detected, Direction, RecurringSeries, SeriesStatus, MAX_LATE_DAYS,
};
use crate::reports::edit::ReportDataError;
use crate::reports::model::{RejectedContinuation, SeriesKey};
use crate::reports::salary::{name_key, MAX_PAYER_NAME_LEN};
use crate::reports::text::{is_valid_creditor_id, normalize_identifier};
use crate::sepa::validate_any_iban;
use crate::{Database, Date, Money, Transaction};

/// A payment that may be the missing one of a recurring payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedPayment {
    pub transaction: u64,
    /// Its booking date.
    pub date: Date,
    /// As a magnitude.
    pub amount: Money,
    /// The counterparty as the bank wrote it; may be empty.
    pub name: String,
}

/// Who a transaction is with, by all it says.
#[derive(Debug, PartialEq, Eq)]
struct Payee {
    creditor: Option<String>,
    iban: Option<String>,
    name: String,
}

impl Payee {
    fn of(tx: &Transaction) -> Self {
        let creditor = tx.creditor_id.as_deref().map(normalize_identifier).filter(|id| is_valid_creditor_id(id));
        let iban = tx.counterparty_iban.as_deref().and_then(|iban| validate_any_iban(iban).ok());
        Payee { creditor, iban, name: name_key(&tx.counterparty) }
    }

    /// Whether both name the same creditor, account or name.
    fn may_be(&self, other: &Payee) -> bool {
        (self.creditor.is_some() && self.creditor == other.creditor)
            || (self.iban.is_some() && self.iban == other.iban)
            || (!self.name.is_empty() && self.name == other.name)
    }
}

/// A recurring payment whose payment is missing.
struct Missing<'a> {
    index: usize,
    detected: &'a Detected,
    payee: Payee,
    /// The days its payment would be on time.
    from: Date,
    to: Date,
}

impl<'a> Missing<'a> {
    /// That of `detected`, whose latest payment was to `payee`.
    fn of(index: usize, detected: &'a Detected, payee: Payee) -> Self {
        let series = &detected.series;
        let (least, most) = series.cadence.gap_range();
        let day = |gap: i64| series.next_date.add_days(gap - series.cadence.days());
        Missing { index, detected, payee, from: day(least).max(series.last_date.add_days(1)), to: day(most) }
    }

    /// Whether `tx` may be its payment.
    fn may_be(&self, tx: &Transaction) -> bool {
        let series = &self.detected.series;
        let (amount, expected) = (i128::from(tx.amount.minor()), i128::from(series.expected_amount.minor()));
        // More income than usual may be a single payment (a 13th salary), and
        // counting on it every month would be the worse mistake.
        let more_income = amount > 0 && amount > expected;
        (self.from..=self.to).contains(&tx.booking_date)
            && tx.amount.currency() == self.detected.currency()
            && (amount > 0) == (series.key.direction == Direction::In)
            && !more_income
            && is_half_to_double(amount.abs(), expected)
            && self.payee.may_be(&Payee::of(tx))
    }

    /// Whether the user said that `transaction` isn't its payment. The key
    /// said then is one it was marked with, or about the one it has now.
    fn is_rejected(&self, transaction: u64, rejected: &[RejectedContinuation], copies: &Copies) -> bool {
        let series = &self.detected.series;
        let is_its = |key: &SeriesKey| {
            let marked = series.manual.iter();
            let marked =
                marked.flat_map(|marked| marked.earlier.iter().map(|earlier| &earlier.key).chain([&marked.key]));
            marked.chain([&series.key]).any(|own| same_series(own, key))
        };
        rejected.iter().filter(|one| copies.of(one.transaction) == transaction).any(|one| {
            let renamed = copies.other_names(&one.key).into_iter().cloned();
            is_its(&one.key) || renamed.map(|payee| SeriesKey { payee, ..one.key.clone() }).any(|key| is_its(&key))
        })
    }
}

/// Whether `detected` comes monthly or less often and wasn't paid though it was
/// due by `today`.
fn is_missing(detected: &Detected, today: Date) -> bool {
    let series = &detected.series;
    let waited_for = series.next_date <= today && series.status != SeriesStatus::Ended;
    waited_for && series.cadence.is_monthly_or_longer() && !series.own_transfer
}

/// Sets what is suggested for the series of `found`, and returns the series
/// (its index) by payment. `is_open`: the payment is in no series and may be
/// one's. Only where nothing else fits: one payment for the series, and one
/// series for the payment.
pub(in crate::reports) fn suggest(
    found: &mut [Detected],
    database: &Database,
    copies: &Copies,
    today: Date,
    is_open: impl Fn(&Transaction) -> bool,
) -> HashMap<u64, u32> {
    let missing = || found.iter().enumerate().filter(|(_, detected)| is_missing(detected, today));
    let latest: HashSet<u64> = missing().filter_map(|(_, one)| one.series.transactions.last().copied()).collect();
    if latest.is_empty() {
        return HashMap::new();
    }
    let mut payees: HashMap<u64, Payee> =
        database.transactions_with_ids(&latest).map(|tx| (tx.id, Payee::of(tx))).collect();
    let missing = missing().filter_map(|(index, one)| {
        let payee = payees.remove(one.series.transactions.last()?)?;
        Some(Missing::of(index, one, payee))
    });
    let missing: Vec<Missing> = missing.collect();
    let rejected = &database.report_settings.rejected_continuations;
    let mut fitting: Vec<(usize, &Transaction)> = Vec::new();
    for tx in &database.transactions {
        let may_be_of = missing.iter().filter(|one| one.may_be(tx) && !one.is_rejected(tx.id, rejected, copies));
        let of: Vec<usize> = may_be_of.map(|one| one.index).collect();
        if !of.is_empty() && is_open(tx) {
            fitting.extend(of.into_iter().map(|index| (index, tx)));
        }
    }
    let once = |counted: &dyn Fn(&(usize, &Transaction)) -> u64| -> HashSet<u64> {
        let mut times: HashMap<u64, usize> = HashMap::new();
        for one in &fitting {
            *times.entry(counted(one)).or_default() += 1;
        }
        times.into_iter().filter(|(_, times)| *times == 1).map(|(one, _)| one).collect()
    };
    let (series, payments) = (once(&|(index, _)| *index as u64), once(&|(_, tx)| tx.id));
    let mut suggested = HashMap::new();
    for (index, tx) in fitting {
        let Ok(amount) = tx.amount.checked_abs() else { continue };
        if !series.contains(&(index as u64)) || !payments.contains(&tx.id) {
            continue;
        }
        found[index].series.suggested = Some(SuggestedPayment {
            transaction: tx.id,
            date: tx.booking_date,
            amount,
            name: tx.counterparty.trim().chars().take(MAX_PAYER_NAME_LEN).collect(),
        });
        suggested.insert(tx.id, index as u32);
    }
    suggested
}

impl Database {
    /// The user said that `transaction` is the missing payment of the recurring
    /// payment `analysis` suggested it for, which goes on with it as "Belongs
    /// To" proposes.
    pub fn accept_suggested(&mut self, analysis: &Analysis, transaction: u64) -> Result<(), ReportDataError> {
        let tx = self.transaction(transaction).ok_or(ReportDataError::UnknownTransaction)?;
        let joined = analysis.suggested_for(transaction).and_then(|series| {
            let proposal = analysis.recurring_proposal(&[tx]).ok()?;
            analysis.joined(&proposal, series)
        });
        let joined = joined.ok_or(ReportDataError::UnknownSeries)?;
        // Nobody sees this date: one that is late is still waited for.
        let next = joined.proposed_next(joined.cadence, analysis.today().add_days(-MAX_LATE_DAYS));
        let marked = joined.manual(joined.cadence, joined.key.amount, next);
        self.save_recurring(&joined, marked)
    }

    /// The user said that it isn't: it isn't suggested for it again.
    pub fn reject_suggested(&mut self, analysis: &Analysis, transaction: u64) -> Result<(), ReportDataError> {
        let series = analysis.suggested_for(transaction).ok_or(ReportDataError::UnknownSeries)?;
        for key in said_keys(series) {
            self.reject_continuation(key.clone(), transaction)?;
        }
        Ok(())
    }

    /// Whether the user answered since `analysis` was made, which still
    /// suggests `transaction`.
    pub fn is_suggestion_answered(&self, analysis: &Analysis, transaction: u64) -> bool {
        let settings = &self.report_settings;
        let is_marked = settings.manual_recurring.iter().any(|marked| marked.transaction == transaction);
        let is_rejected = |key: &SeriesKey| {
            settings.rejected_continuations.iter().any(|one| one.transaction == transaction && one.key == *key)
        };
        is_marked || analysis.suggested_for(transaction).is_some_and(|series| said_keys(series).any(is_rejected))
    }
}

/// The keys a "No" about `series` is kept under: a marked one learns new
/// amounts, and what it was marked with stays; without the mark, it is known by
/// what it has learned.
fn said_keys(series: &RecurringSeries) -> impl Iterator<Item = &SeriesKey> {
    let marked = series.manual.as_ref().map(|marked| &marked.key);
    marked.into_iter().chain(Some(&series.key).filter(move |key| Some(*key) != marked))
}

#[cfg(test)]
mod tests;
