/* reports/change.rs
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

// What changed in a period, and why (design: docs/architecture.md,
// "Reports engine"): the change of the selection's total from the day
// before the period began to its last day (today for the current one),
// split exactly into
//
//     moved in - moved out + income - spending + securities + still booking
//
// - income, spending and the money moved are the period's report
//   (`aggregate`), the same figures the Reports tab shows; the money moved
//   adds what the selection's securities accounts got from outside it: a
//   purchase paid by an account outside the selection is money moved in
//   (a sale's proceeds to one moved out), on the payment's day; an entry
//   without a linked payment counts so on its trade day if its depot's
//   reference account is outside the selection or the selection has only
//   securities accounts;
// - securities is what the securities gained or lost (`depot::change`);
// - still booking is the rest: pending entries, trades paid but not in the
//   holdings yet or the reverse, a transfer whose other side is booked in
//   another period.
//
// Nothing is estimated and no partial sum is shown: a part that can't be
// known is a `Gap` with its reason, and then the rest isn't known either.
// The change of a cash account is the sum of its transactions since the
// period began (its balance less what it was then, as the balance history
// reconstructs it); of a securities account its value then and now. More
// than one currency: the change per currency, the parts in the report
// currency only, the money moved, the securities and the rest unknown.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::aggregate::Filter;
use super::analysis::{Analysis, Counterpart, NONE};
use super::periods::Period;
use super::scope::ReportScope;
use crate::depot::change::{securities_change, DepotChange, Statement, Unknown};
use crate::depot::{EntryKind, EntryState, SecurityEntry};
use crate::{AccountType, BankExtras, Currency, Database, Date, Money, MoneyError};

/// What a period's change needs of one securities account.
#[derive(Debug)]
pub(super) struct DepotFacts {
    pub(super) id: u64,
    /// Index into `Analysis::accounts`.
    pub(super) account: u32,
    /// Its reference account (by index), if it has one Kontofux knows.
    pub(super) reference: Option<u32>,
    /// Oldest first.
    pub(super) statements: Vec<Statement>,
    /// The counted ones, without notes and what else the bank said.
    pub(super) entries: Vec<SecurityEntry>,
}

impl DepotFacts {
    /// The facts of every securities account of `database`; `index` gives
    /// an account's index into `Analysis::accounts`.
    pub(super) fn of_database(database: &Database, index: &HashMap<u64, u32>) -> Vec<DepotFacts> {
        database
            .accounts()
            .filter(|account| account.account_type == AccountType::Depot)
            .filter_map(|account| {
                Some(DepotFacts {
                    id: account.id,
                    account: *index.get(&account.id)?,
                    reference: account.reference_account_id().and_then(|id| index.get(&id).copied()),
                    statements: database.depot_snapshots(account.id).into_iter().map(Statement::of).collect(),
                    entries: database
                        .security_entries(account.id)
                        .filter(|entry| entry.state == EntryState::Counted)
                        .map(|entry| SecurityEntry { note: None, extras: BankExtras::default(), ..entry.clone() })
                        .collect(),
                })
            })
            .collect()
    }
}

/// Why a part of a period's change isn't known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    /// A securities account's value or gain (`depot::change`).
    Depot(Unknown),
    /// The selection has money in more than one currency.
    Currencies,
    /// A purchase or sale isn't linked to its payment, which may have come
    /// from inside the selection or from outside.
    Unlinked,
    /// A purchase or sale has no amount and no linked payment.
    AmountMissing,
    /// A booking was taken for a securities trade by its text, without an
    /// entry linked to it.
    TradeByText,
    /// A sum is too large.
    Overflow,
}

/// A part that isn't known, and why; `account`: the account it is about,
/// if one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub account: Option<u64>,
    pub reason: GapReason,
}

impl Gap {
    fn of(account: u64, reason: GapReason) -> Gap {
        Gap { account: Some(account), reason }
    }
}

/// The money moved between the selection and everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub moved_in: Money,
    pub moved_out: Money,
}

/// A period's change and its parts (see the module documentation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodChange {
    pub period: Period,
    /// Its last day counted: the period's, or today for the current one.
    pub through: Date,
    /// The report currency: every part is in it.
    pub currency: Currency,
    /// The change of the total, one amount per currency (the report
    /// currency first).
    pub change: Result<Vec<Money>, Gap>,
    /// The report's.
    pub income: Money,
    /// The report's.
    pub spending: Money,
    /// The report's, with what securities accounts got from outside.
    pub moved: Result<Moved, Gap>,
    /// What the securities gained (below zero: lost); `None` without a
    /// securities account.
    pub securities: Option<Result<Money, Gap>>,
    /// The rest, only if every part is known and it isn't zero.
    pub still_booking: Option<Money>,
    /// Each securities account of the selection, in the order of
    /// `Analysis::accounts`.
    pub depots: Vec<(u64, DepotChange)>,
}

impl PeriodChange {
    /// The oldest day of the securities accounts' newest prices, if any is
    /// known.
    pub fn oldest_prices(&self) -> Option<Date> {
        self.depots.iter().filter_map(|(_, change)| change.values.ok()?.end_day).min()
    }
}

impl Analysis {
    /// The change of period `index` in `scope` and its parts; `None` for an
    /// index out of range.
    pub fn period_change(&self, scope: ReportScope, index: usize) -> Option<Result<PeriodChange, MoneyError>> {
        let filter = self.filter(scope);
        let period = *filter.periods().get(index)?;
        Some(self.build_report(&filter, index, period).map(|report| {
            let through = period.end.min(self.today);
            let parts = Parts::new(self, &filter, period, through);
            parts.finish(report.currency, report.income, report.spending, (report.moved_in, report.moved_out))
        }))
    }

    /// Whether the account at `index` is a securities account.
    fn is_depot(&self, index: u32) -> bool {
        self.account_info[index as usize].is_some_and(|info| info.account_type == AccountType::Depot)
    }
}

/// The parts of a period's change worked out over the analysis.
struct Parts<'a> {
    analysis: &'a Analysis,
    filter: &'a Filter<'a>,
    period: Period,
    through: Date,
    depots: Vec<(&'a DepotFacts, DepotChange)>,
}

impl<'a> Parts<'a> {
    fn new(analysis: &'a Analysis, filter: &'a Filter<'a>, period: Period, through: Date) -> Self {
        let payment = |transaction: u64| {
            let row = analysis.rows[*analysis.depot_payment_rows.get(&transaction)? as usize];
            Money::from_minor(row.amount, row.currency).checked_abs().ok()
        };
        let depots = analysis
            .depots
            .iter()
            .filter(|depot| filter.mask[depot.account as usize])
            .map(|depot| (depot, securities_change(&depot.statements, &depot.entries, &payment, period.start, through)))
            .collect();
        Parts { analysis, filter, period, through, depots }
    }

    fn finish(self, currency: Currency, income: Money, spending: Money, moved: (Money, Money)) -> PeriodChange {
        let change = self.change(currency);
        let currencies = self.currencies(currency);
        let single = |gap: Option<Gap>| match gap {
            Some(gap) => Err(gap),
            None if currencies.len() > 1 => Err(Gap { account: None, reason: GapReason::Currencies }),
            None => Ok(()),
        };
        let moved = single(None).and_then(|()| self.moved(moved));
        let securities = (!self.depots.is_empty()).then(|| single(None).and_then(|()| self.securities(currency)));
        let still_booking = match (&change, &moved, &securities) {
            (Ok(change), Ok(moved), securities) if currencies.len() <= 1 => {
                let securities = match securities {
                    Some(Ok(gain)) => Some(gain.minor()),
                    Some(Err(_)) => None,
                    None => Some(0),
                };
                securities.and_then(|securities| {
                    let total = change.iter().find(|amount| amount.currency() == currency)?.minor();
                    let parts = i128::from(moved.moved_in.minor()) - i128::from(moved.moved_out.minor())
                        + i128::from(income.minor())
                        - i128::from(spending.minor())
                        + i128::from(securities);
                    let rest = i128::from(total) - parts;
                    (rest != 0).then(|| Money::from_minor_i128(rest, currency).ok()).flatten()
                })
            }
            _ => None,
        };
        PeriodChange {
            period: self.period,
            through: self.through,
            currency,
            change,
            income,
            spending,
            moved,
            securities,
            still_booking,
            depots: self.depots.iter().map(|(depot, change)| (depot.id, *change)).collect(),
        }
    }

    /// The change of the total per currency, the report currency first.
    fn change(&self, currency: Currency) -> Result<Vec<Money>, Gap> {
        let mut sums: BTreeMap<Currency, i128> = BTreeMap::new();
        for row in self.cash_rows() {
            *sums.entry(row.currency).or_default() += i128::from(row.amount);
        }
        for (depot, change) in &self.depots {
            let values = change.values.map_err(|reason| Gap::of(depot.id, GapReason::Depot(reason)))?;
            if values.start_day.is_some() || values.end_day.is_some() {
                *sums.entry(values.end.currency()).or_default() +=
                    i128::from(values.end.minor()) - i128::from(values.start.minor());
            }
        }
        sums.entry(currency).or_default();
        let mut amounts = Vec::with_capacity(sums.len());
        let first = sums.remove(&currency).unwrap_or_default();
        for (currency, sum) in std::iter::once((currency, first)).chain(sums.into_iter().filter(|(_, sum)| *sum != 0)) {
            amounts.push(
                Money::from_minor_i128(sum, currency)
                    .map_err(|_| Gap { account: None, reason: GapReason::Overflow })?,
            );
        }
        Ok(amounts)
    }

    /// The currencies of the selection's money in the period: of its
    /// transactions and of its securities accounts' values.
    fn currencies(&self, currency: Currency) -> BTreeSet<Currency> {
        let mut currencies: BTreeSet<Currency> = self.cash_rows().map(|row| row.currency).collect();
        currencies.extend(
            self.depots
                .iter()
                .filter_map(|(_, change)| change.values.ok())
                .filter(|values| values.start_day.is_some() || values.end_day.is_some())
                .map(|values| values.end.currency()),
        );
        currencies.insert(currency);
        currencies
    }

    /// The transactions of the selection's cash accounts since the period
    /// began, through its last day (for the current period: also those the
    /// bank dates later, which its balance holds).
    fn cash_rows(&self) -> impl Iterator<Item = &'a super::analysis::Row> + '_ {
        let analysis = self.analysis;
        let last = if self.through == analysis.today { Date::MAX } else { self.through };
        analysis
            .rows_between(self.period.start, last)
            .iter()
            .filter(|row| self.filter.mask[row.account as usize] && !analysis.is_depot(row.account))
    }

    /// The report's money moved (`report`: in, out) with what the
    /// selection's securities accounts got from outside it.
    fn moved(&self, report: (Money, Money)) -> Result<Moved, Gap> {
        let analysis = self.analysis;
        let mask = &self.filter.mask;
        let currency = report.0.currency();
        let (mut moved_in, mut moved_out) = (i128::from(report.0.minor()), i128::from(report.1.minor()));
        let has_cash = (0..mask.len()).any(|index| mask[index] && !analysis.is_depot(index as u32));
        let in_period = |day: Date| day >= self.period.start && day <= self.through;
        for (depot, _) in &self.depots {
            for entry in &depot.entries {
                let (trade, bought) = match &entry.kind {
                    EntryKind::Buy(trade) => (trade, true),
                    EntryKind::Sell(trade) => (trade, false),
                    _ => continue,
                };
                let row = entry.payment.transaction().and_then(|id| analysis.depot_payment_rows.get(&id));
                let amount = match row.map(|&index| analysis.rows[index as usize]) {
                    Some(row) => {
                        if !in_period(row.day) || row.booked > self.period.end || mask[row.account as usize] {
                            // Another period's, or paid inside the selection.
                            continue;
                        }
                        Money::from_minor(row.amount, row.currency)
                    }
                    None if !in_period(entry.date) => continue,
                    None => {
                        let settlement = trade.settlement.ok_or(Gap::of(depot.id, GapReason::AmountMissing))?;
                        let outside = depot.reference.is_some_and(|reference| !mask[reference as usize]);
                        if has_cash && !outside {
                            return Err(Gap::of(depot.id, GapReason::Unlinked));
                        }
                        // Paid from outside: money out there for a purchase.
                        if bought {
                            settlement.checked_neg().map_err(|_| Gap::of(depot.id, GapReason::Overflow))?
                        } else {
                            settlement
                        }
                    }
                };
                if amount.currency() != currency {
                    return Err(Gap::of(depot.id, GapReason::Currencies));
                }
                // The other side of the money that left or reached the
                // account outside.
                let minor = -i128::from(amount.minor());
                moved_in += minor.max(0);
                moved_out += (-minor).max(0);
            }
        }
        let depots: Vec<u32> = self.depots.iter().map(|(depot, _)| depot.account).collect();
        let by_text = analysis.rows_between(self.period.start, self.through).iter().find(|row| {
            row.counterpart == Counterpart::None
                && row.trade != NONE
                && row.booked <= self.period.end
                && analysis.trade_depots[row.trade as usize].iter().any(|depot| depots.contains(depot))
        });
        if let Some(row) = by_text {
            return Err(Gap::of(analysis.accounts[row.account as usize], GapReason::TradeByText));
        }
        let money = |minor: i128| {
            Money::from_minor_i128(minor, currency).map_err(|_| Gap { account: None, reason: GapReason::Overflow })
        };
        Ok(Moved { moved_in: money(moved_in)?, moved_out: money(moved_out)? })
    }

    /// What the securities gained, summed over the securities accounts.
    fn securities(&self, currency: Currency) -> Result<Money, Gap> {
        let mut sum = 0i128;
        for (depot, change) in &self.depots {
            let trades = change.trades.map_err(|reason| Gap::of(depot.id, GapReason::Depot(reason)))?;
            let values = change.values.map_err(|reason| Gap::of(depot.id, GapReason::Depot(reason)))?;
            if values.start_day.is_none() && values.end_day.is_none() {
                continue;
            }
            if trades.gain.currency() != currency {
                return Err(Gap::of(depot.id, GapReason::Currencies));
            }
            sum += i128::from(trades.gain.minor());
        }
        Money::from_minor_i128(sum, currency).map_err(|_| Gap { account: None, reason: GapReason::Overflow })
    }
}

#[cfg(test)]
mod tests;
