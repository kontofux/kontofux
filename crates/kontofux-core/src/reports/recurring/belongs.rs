/* belongs.rs
 *
 * Copyright 2026 Niklas Hoffmann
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

// "Belongs To": a payment (or the recurring payment it is in) continues
// another recurring payment whose amount or payee changed, or is an older
// payment of it. The one that goes on is a mark (`ManualRecurring`) of the
// latest payment; what the other one was known by becomes its earlier keys.
// Nothing is written to transactions.

use std::collections::HashSet;

use super::{near, payee_key, Analysis, Detected, RecurringProposal, RecurringSeries, SeriesStatus, CLUSTER};
use crate::reports::edit::ReportDataError;
use crate::reports::model::{EarlierSeries, ManualRecurring, PayeeKey, SeriesKey};
use crate::reports::salary::name_key;
use crate::{Database, Date, Money, Transaction};

/// The recurring payment a [`RecurringProposal`] was joined with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continued {
    /// Its payee as the bank wrote it.
    pub name: String,
    /// What it expected so far, as a magnitude.
    pub amount: Money,
    /// Whether it goes on with the payment the user chose; if not, that one
    /// is an older payment of it.
    pub goes_on: bool,
}

/// What becomes the past of a proposal's recurring payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Joined {
    /// Its payments, those of every copy of an account.
    transactions: HashSet<u64>,
    /// The keys it was marked with, if by hand.
    keys: Vec<EarlierSeries>,
    /// The last day its payments belong to the past.
    until: Date,
    /// The decision that it has ended, which no longer applies.
    ended: Option<SeriesKey>,
    shown: Continued,
}

impl RecurringProposal {
    /// The recurring payment it was joined with ([`Analysis::joined`]).
    pub fn continued(&self) -> Option<&Continued> {
        self.continues.as_ref().map(|joined| &joined.shown)
    }

    /// Whether its payments are a recurring payment already.
    pub fn is_series(&self) -> bool {
        self.current.is_some()
    }
}

impl Analysis {
    /// What to propose for the series at `index`, with `payee` as its latest
    /// chosen payment names it.
    pub(super) fn series_proposal(&self, index: u32, payee: PayeeKey) -> RecurringProposal {
        let detected = &self.recurring[index as usize];
        let series = &detected.series;
        let marked = series.manual.as_ref();
        let amount = detected.changed_to.filter(|_| marked.is_none()).unwrap_or(series.expected_amount);
        RecurringProposal {
            key: SeriesKey {
                payee: marked.map_or(payee, |marked| marked.key.payee.clone()),
                direction: series.key.direction,
                amount,
            },
            name: series.name.clone(),
            cadence: series.cadence,
            last_date: series.last_date,
            recent_days: detected.recent_days.clone(),
            current: Some((series.cadence, series.next_date)),
            // Marked on another one, it would expect the next one after that.
            transaction: detected.latest,
            existing: series.manual.clone(),
            own: self.transactions_of(index),
            continues: None,
        }
    }

    /// The transactions of the series at `index`, those of every copy.
    fn transactions_of(&self, index: u32) -> HashSet<u64> {
        self.series_of.iter().filter(|(_, &series)| series == index).map(|(&transaction, _)| transaction).collect()
    }

    /// The series the payments of `proposal` are in.
    fn own_series(&self, proposal: &RecurringProposal) -> Option<&Detected> {
        self.series_of.get(&proposal.transaction).map(|&index| &self.recurring[index as usize])
    }

    /// The day the payments of `proposal` start as they are paid now.
    fn own_since(&self, proposal: &RecurringProposal) -> Date {
        self.own_series(proposal).map_or(proposal.last_date, |own| own.since)
    }

    /// The recurring payments that of `proposal` may belong to, the likeliest
    /// first: money the same way in the same currency, ended ones too. Not
    /// one that was paid beside its own.
    pub fn recurring_candidates(&self, proposal: &RecurringProposal) -> Vec<&RecurringSeries> {
        let own = self.own_series(proposal);
        let since = self.own_since(proposal);
        let mut candidates: Vec<_> = self
            .recurring
            .iter()
            .filter(|detected| {
                let series = &detected.series;
                let is_own = series.transactions.contains(&proposal.transaction);
                let same_way = series.key.direction == proposal.key.direction
                    && detected.currency() == proposal.key.amount.currency();
                let joins = if !self.goes_on_with(detected, proposal) {
                    own.is_none_or(|own| own.series.status != SeriesStatus::Active)
                } else {
                    // It may have been paid once more beside the new one.
                    detected.first < since && since.days_until(series.last_date) <= series.cadence.days()
                };
                !is_own && same_way && !series.own_transfer && joins
            })
            .map(|detected| (likeness(&detected.series, proposal), &detected.series))
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.transactions.cmp(&b.1.transactions)));
        candidates.into_iter().map(|(_, series)| series).collect()
    }

    /// Whether `detected` would go on with `proposal`, and not have it as an
    /// older payment: also if its old payee was paid once more on its day after
    /// the first payment to another one.
    fn goes_on_with(&self, detected: &Detected, proposal: &RecurringProposal) -> bool {
        let series = &detected.series;
        if proposal.last_date >= series.last_date {
            return true;
        }
        let day_of = |id: u64| self.rows.iter().find(|row| row.transaction == id).map(|row| row.booked);
        let [.., before, _] = series.transactions[..] else { return false };
        let (low, high) = series.cadence.gap_range();
        proposal.key.payee != series.key.payee
            && self.own_series(proposal).is_none()
            && day_of(before).is_some_and(|before| {
                before < proposal.last_date && (low..=high).contains(&before.days_until(series.last_date))
            })
    }

    /// `proposal` once it belongs to `series` (one of
    /// [`Self::recurring_candidates`]): that series goes on with its amount
    /// and payee, or, if it was paid since, as it is, with an older payment
    /// more. `None` if there is no such series.
    pub fn joined(&self, proposal: &RecurringProposal, series: &RecurringSeries) -> Option<RecurringProposal> {
        let index = *self.series_of.get(series.transactions.last()?)?;
        let detected = &self.recurring[index as usize];
        let series = &detected.series;
        let marked_as = |marked: Option<&ManualRecurring>, until: Date| -> Vec<EarlierSeries> {
            let own = marked.map(|marked| EarlierSeries { key: marked.key.clone(), until });
            let before = marked.into_iter().flat_map(|marked| marked.earlier.iter().cloned());
            before.map(|earlier| EarlierSeries { until: earlier.until.min(until), ..earlier }).chain(own).collect()
        };
        let shown = |goes_on| Continued { name: series.name.clone(), amount: series.expected_amount, goes_on };
        if !self.goes_on_with(detected, proposal) {
            let until = proposal.last_date;
            let joined = Joined {
                transactions: proposal.own.clone(),
                keys: marked_as(proposal.existing.as_ref(), until),
                until,
                ended: None,
                shown: shown(false),
            };
            let going_on = self.series_proposal(index, series.key.payee.clone());
            return Some(RecurringProposal { continues: Some(joined), ..going_on });
        }
        // Also what was paid once more beside the new one: it isn't to come again.
        let until = self.own_since(proposal).add_days(-1).max(series.last_date);
        let joined = Joined {
            transactions: self.transactions_of(index),
            keys: marked_as(series.manual.as_ref(), until),
            until,
            ended: series.decision.as_ref().map(|decision| decision.key.clone()),
            shown: shown(true),
        };
        let mut going_on = RecurringProposal {
            cadence: series.cadence,
            current: proposal.current.filter(|(cadence, _)| *cadence == series.cadence),
            continues: Some(joined),
            ..proposal.clone()
        };
        if series.key.payee == proposal.key.payee && self.own_series(proposal).is_none() {
            // The same payee is still paid on its usual day of the month.
            going_on.recent_days.extend(&detected.recent_days);
            going_on.recent_days.truncate(super::MAX_TYPICAL_DAY_PAYMENTS);
        }
        Some(going_on)
    }
}

/// How unlikely `series` is the one of `proposal`: another payee, another
/// time than it was due, another amount.
fn likeness(series: &RecurringSeries, proposal: &RecurringProposal) -> (u8, bool, i128) {
    let same_creditor = match (&series.key.payee, &proposal.key.payee) {
        (PayeeKey::Mandate { creditor_id: one, .. }, PayeeKey::Mandate { creditor_id: other, .. }) => one == other,
        _ => false,
    };
    let (one, other) = (name_key(&series.name), name_key(&proposal.name));
    let first_word = |name: &str| name.split(' ').next().unwrap_or_default().to_string();
    let payee = if series.key.payee == proposal.key.payee {
        0
    } else if same_creditor || one == other {
        1
    } else if first_word(&one) == first_word(&other) {
        2
    } else {
        3
    };
    let not_due = series.next_date.days_until(proposal.last_date).abs() > series.cadence.grace_days();
    let (amount, wanted) =
        (i128::from(series.expected_amount.minor()).max(1), i128::from(proposal.key.amount.minor()).max(1));
    (payee, not_due, (amount - wanted).abs() * 1000 / amount.max(wanted))
}

/// Adds to `earlier` what `payments` up to `until` were known by, the newest
/// first, unless a key there already stands for them or `now` does.
fn add_keys(
    earlier: &mut Vec<EarlierSeries>,
    mut payments: Vec<&Transaction>,
    until: Date,
    now: impl Fn(&SeriesKey) -> bool,
) {
    payments.retain(|tx| tx.booking_date <= until);
    payments.sort_unstable_by_key(|tx| std::cmp::Reverse((tx.booking_date, tx.id)));
    let last = payments.first().map(|tx| tx.booking_date);
    for tx in payments {
        let (Some(payee), Ok(amount)) = (payee_key(tx), tx.amount.checked_abs()) else { continue };
        let direction = if tx.amount.minor() > 0 { super::Direction::In } else { super::Direction::Out };
        let key = SeriesKey { payee, direction, amount };
        let known =
            |one: &EarlierSeries| tx.booking_date <= one.until && about(&key, &one.key) && one.key.payee == key.payee;
        if amount.minor() == 0 || now(&key) || earlier.iter().any(known) {
            continue;
        }
        // How it was paid last counts for the whole time until it changed: a
        // payment of then may be booked or imported later.
        let until = if Some(tx.booking_date) == last { until } else { tx.booking_date };
        earlier.push(EarlierSeries { key, until });
    }
}

/// Whether the amount of `key` is about that of `other`.
fn about(key: &SeriesKey, other: &SeriesKey) -> bool {
    let wanted = i128::from(other.amount.minor());
    let apart = (i128::from(key.amount.minor()) - wanted).abs();
    key.amount.currency() == other.amount.currency()
        && key.direction == other.direction
        && near(apart, wanted, key.amount.currency(), CLUSTER)
}

impl Database {
    /// Stores what the user confirmed in "Mark as Recurring…": `marked`, made
    /// from `proposal`. What its payments, and those of the recurring payment
    /// it continues, were known by before becomes its earlier keys, so that
    /// they stay its payments; that one's mark stays stored beneath it, and
    /// is back when this one is removed.
    pub fn save_recurring(
        &mut self,
        proposal: &RecurringProposal,
        mut marked: ManualRecurring,
    ) -> Result<(), ReportDataError> {
        add_keys(&mut marked.earlier, self.transactions_with_ids(&proposal.own).collect(), proposal.last_date, |key| {
            about(key, &marked.key)
        });
        if let Some(joined) = &proposal.continues {
            marked.earlier.extend(joined.keys.iter().cloned());
            add_keys(
                &mut marked.earlier,
                self.transactions_with_ids(&joined.transactions).collect(),
                joined.until,
                |_| false,
            );
        }
        let decisions = self.report_settings.recurring.clone();
        self.set_manual_recurring(proposal.existing.as_ref().map(|existing| &existing.key), marked)?;
        match &proposal.continues {
            // An older payment more says nothing about whether it goes on.
            Some(joined) if !joined.shown.goes_on => self.report_settings.recurring = decisions,
            Some(Joined { ended: Some(ended), .. }) => {
                self.report_settings.recurring.retain(|decided| decided.key != *ended);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
