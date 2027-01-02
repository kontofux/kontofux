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
// - still booking is the rest: pending entries (the report counts them, the
//   balance doesn't yet), entries the bank dates after the period, trades
//   paid but not in the holdings yet or the reverse, a transfer whose other
//   side is booked in another period. With all accounts, what a trade
//   without a linked payment may explain is named after it instead (but for
//   the pending entries and those dated after the period).
//
// Nothing is estimated and no partial sum is shown: a part that can't be
// known is a `Gap` with its reason, and then the rest isn't known either.
// The change of a cash account is its balance now less what it was before the
// period, both from `known_balance` like the balance history beside it: where
// that shows nothing before the period, the change isn't known either (but for
// an account kept by hand, whose entries are all its changes). That of a
// securities account is its value then and now. More
// than one currency: the change per currency, the parts in the report
// currency only, the money moved, the securities and the rest unknown.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::aggregate::{Filter, PeriodReport};
use super::analysis::{Analysis, Counterpart, NONE};
use super::periods::Period;
use super::scope::ReportScope;
use crate::depot::change::{securities_change, DepotChange, Statement, Unknown};
use crate::depot::{EntryKind, EntryState, SecurityEntry};
use crate::{AccountType, BankExtras, Currency, Database, Date, Money, MoneyError, UnknownBalance};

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
    /// An account's balance from before the period (`crate::known_balance`).
    Balance(UnknownBalance),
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
    /// The rest, only if every part is known and it isn't zero; beside a
    /// trade without a linked payment only the pending entries and the
    /// bookings the bank dates after the period.
    pub still_booking: Option<Money>,
    /// The rest a trade without a linked payment may explain (all
    /// accounts: it was taken as paid inside), without the pending entries
    /// and the bookings dated after the period, with why.
    pub unexplained: Option<(Money, Gap)>,
    /// The report's: currencies of transactions left out of income,
    /// spending and the money moved.
    pub excluded_currencies: Vec<Currency>,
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
            parts.finish(&report)
        }))
    }

    /// Whether the account at `index` is a securities account.
    pub(super) fn is_depot(&self, index: u32) -> bool {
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

    fn finish(&self, report: &PeriodReport) -> PeriodChange {
        let (currency, income, spending) = (report.currency, report.income, report.spending);
        let change = self.change(currency);
        let currencies = self.currencies(currency);
        let single = |gap: Option<Gap>| match gap {
            Some(gap) => Err(gap),
            None if currencies.len() > 1 => Err(Gap { account: None, reason: GapReason::Currencies }),
            None => Ok(()),
        };
        // The report's: its money moved has what the securities accounts got
        // from outside (`Analysis::depot_flows`).
        let moved = single(report.moved_gap).map(|()| Moved { moved_in: report.moved_in, moved_out: report.moved_out });
        let securities = (!self.depots.is_empty()).then(|| single(None).and_then(|()| self.securities(currency)));
        let rest = match (&change, &moved, &securities) {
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
        // A trade taken as paid inside may be what doesn't add up.
        let unlinked =
            rest.and_then(|_| self.analysis.depot_flows(self.filter, self.period.start, self.period.end).unlinked);
        let (still_booking, unexplained) = match (rest, unlinked) {
            (Some(rest), Some(gap)) => {
                // What is pending or dated after the period is still being
                // booked; only what remains may be the trade's.
                let ahead = self.not_booked_in_period(currency);
                let not_linked = i128::from(rest.minor()) - ahead;
                let money = |minor: i128| Money::from_minor_i128(minor, currency).ok().filter(|m| !m.is_zero());
                (money(ahead), money(not_linked).map(|amount| (amount, gap)))
            }
            (rest, _) => (rest, None),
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
            unexplained,
            excluded_currencies: report.excluded_currencies.clone(),
            depots: self.depots.iter().map(|(depot, change)| (depot.id, *change)).collect(),
        }
    }

    /// The change of the total per currency, the report currency first.
    fn change(&self, currency: Currency) -> Result<Vec<Money>, Gap> {
        let mut sums: BTreeMap<Currency, i128> = BTreeMap::new();
        // The current period's change goes to today's balance, with what the
        // bank dates later but has booked.
        let through = (self.through != self.analysis.today).then_some(self.through);
        for (index, trace) in self.analysis.traces.iter().enumerate() {
            let Some(trace) = trace.as_ref().filter(|_| self.filter.mask[index]) else { continue };
            if self.analysis.is_depot(index as u32) {
                continue;
            }
            let part = trace
                .change(self.period.start.add_days(-1), through)
                .map_err(|reason| Gap::of(trace.account_id, GapReason::Balance(reason)))?;
            *sums.entry(trace.currency).or_default() += part;
        }
        for (depot, change) in &self.depots {
            let values = change.values.map_err(|reason| Gap::of(depot.id, GapReason::Depot(reason)))?;
            if values.start_day.is_some() || values.end_day.is_some() {
                // Without what trades between its earlier statement and the
                // period's start cost: they are no part of the period.
                let part = values.change().map_err(|reason| Gap::of(depot.id, GapReason::Depot(reason)))?;
                *sums.entry(values.end.currency()).or_default() += i128::from(part.minor());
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
    /// bank dates later, which its balance holds once they are booked).
    fn cash_rows(&self) -> impl Iterator<Item = &'a super::analysis::Row> + '_ {
        let analysis = self.analysis;
        let last = if self.through == analysis.today { Date::MAX } else { self.through };
        analysis
            .rows_between(self.period.start, last)
            .iter()
            .filter(|row| self.filter.mask[row.account as usize] && !analysis.is_depot(row.account))
    }

    /// The part of the selection's change in `currency` that entries not
    /// booked in the period make up: bookings the bank dates after its end
    /// (counted in the change, not in the report), less the pending entries
    /// in it (counted in the report, not in the change).
    fn not_booked_in_period(&self, currency: Currency) -> i128 {
        self.cash_rows()
            .filter(|row| row.currency == currency)
            .map(|row| match (row.pending, row.booked > self.period.end) {
                (false, true) => i128::from(row.amount),
                (true, false) => -i128::from(row.amount),
                (false, false) | (true, true) => 0,
            })
            .sum()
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

/// Money a scope's securities accounts got from outside it, or sent out of
/// it, in a period: the other side of a trade paid by an account outside
/// the scope. Money in above zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DepotFlow {
    pub(super) day: Date,
    pub(super) amount: i128,
    /// The account outside the scope it came from or went to.
    pub(super) counterpart: Counterpart,
    /// The payment, if a transaction is linked to the trade.
    pub(super) transaction: Option<u64>,
}

/// The [`DepotFlow`]s of a period, and why they may be incomplete.
#[derive(Debug, Default)]
pub(super) struct DepotFlows {
    pub(super) flows: Vec<DepotFlow>,
    pub(super) gap: Option<Gap>,
    /// With all accounts: a trade without a linked payment, taken as paid
    /// inside. What doesn't add up is then named after it, not as still
    /// being booked.
    pub(super) unlinked: Option<Gap>,
}

impl Analysis {
    /// What the securities accounts of the scope `filter` got from outside
    /// it from `start` to `end`, as the reports' money moved counts it:
    ///
    /// - a trade whose linked payment is outside the scope: the payment's
    ///   other side, on its day; one inside is internal;
    /// - a trade without a linked payment, on its trade day: paid inside if
    ///   the scope holds every account (all accounts); from outside if the
    ///   scope has only securities accounts (from their reference account if
    ///   known); else it isn't known (a gap), as it may have been paid from
    ///   inside or outside: where money went is never guessed;
    /// - a booking outside the scope taken for a trade with one of the
    ///   scope's depots by its text alone: not known (it may be one of the
    ///   trades above). One inside the scope is internal and moves nothing.
    pub(super) fn depot_flows(&self, filter: &Filter, start: Date, end: Date) -> DepotFlows {
        let mask = &filter.mask;
        let mut result = DepotFlows::default();
        let depots: Vec<&DepotFacts> = self.depots.iter().filter(|depot| mask[depot.account as usize]).collect();
        if depots.is_empty() {
            return result;
        }
        let mut gap = |gap: Gap| {
            result.gap.get_or_insert(gap);
        };
        let mut unlinked = None;
        let has_cash = (0..mask.len()).any(|index| mask[index] && !self.is_depot(index as u32));
        let everything = self.account_info.iter().zip(mask.iter()).all(|(info, &included)| info.is_none() || included);
        let mut flows = Vec::new();
        for depot in &depots {
            for entry in &depot.entries {
                let (trade, bought) = match &entry.kind {
                    EntryKind::Buy(trade) => (trade, true),
                    EntryKind::Sell(trade) => (trade, false),
                    _ => continue,
                };
                let linked = entry.payment.transaction().and_then(|id| self.depot_payment_rows.get(&id));
                if let Some(row) = linked.map(|&index| self.rows[index as usize]) {
                    if row.day < start || row.day > end || row.booked > filter.end() || mask[row.account as usize] {
                        continue;
                    }
                    if row.currency != filter.currency {
                        gap(Gap::of(depot.id, GapReason::Currencies));
                        continue;
                    }
                    let counterpart = Counterpart::Account(row.account);
                    let amount = -i128::from(row.amount);
                    flows.push(DepotFlow { day: row.day, amount, counterpart, transaction: Some(row.transaction) });
                    continue;
                }
                if entry.date < start || entry.date > end {
                    continue;
                }
                if everything {
                    // Paid inside Kontofux, whatever by: it moves nothing,
                    // with or without its amount.
                    unlinked.get_or_insert(Gap::of(depot.id, GapReason::Unlinked));
                    continue;
                }
                if has_cash {
                    // Paid by an account inside or outside: never guessed.
                    gap(Gap::of(depot.id, GapReason::Unlinked));
                    continue;
                }
                // Only securities accounts: the money came from outside.
                let Some(settlement) = trade.settlement else {
                    gap(Gap::of(depot.id, GapReason::AmountMissing));
                    continue;
                };
                let counterpart = depot
                    .reference
                    .filter(|&reference| !mask[reference as usize])
                    .map_or(Counterpart::Unknown, Counterpart::Account);
                if settlement.currency() != filter.currency {
                    gap(Gap::of(depot.id, GapReason::Currencies));
                    continue;
                }
                let minor = i128::from(settlement.minor());
                let amount = if bought { minor } else { -minor };
                flows.push(DepotFlow { day: entry.date, amount, counterpart, transaction: None });
            }
        }
        let scope_depots: Vec<u32> = depots.iter().map(|depot| depot.account).collect();
        let by_text = self.rows_between(start, end).iter().find(|row| {
            !mask[row.account as usize]
                && row.counterpart == Counterpart::None
                && row.trade != NONE
                && row.booked <= filter.end()
                && self.trade_depots[row.trade as usize].iter().any(|depot| scope_depots.contains(depot))
        });
        if let Some(row) = by_text {
            gap(Gap::of(self.accounts[row.account as usize], GapReason::TradeByText));
        }
        flows.sort_by_key(|flow| flow.day);
        result.flows = flows;
        result.unlinked = unlinked;
        result
    }
}

#[cfg(test)]
mod tests;
