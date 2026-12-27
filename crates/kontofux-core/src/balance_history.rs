/* balance_history.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The balance of some accounts over time: per period for the chart, per day
//! for the list of transactions. Both take each account's past from
//! [`crate::known_balance`] and show nothing for one before it is known.

use std::collections::BTreeMap;

use crate::database::{period_key, period_start};
use crate::known_balance::{BalanceTrace, KnownSince, UnknownBalance};
use crate::{
    Account, AccountType, BalancePeriod, BalancePoint, Currency, Database, Date, Money, MoneyError, MAX_BALANCE_POINTS,
};

/// The balance of some accounts over time; see [`Database::balance_history`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BalanceHistory {
    /// By currency, then by period, without a gap.
    pub points: Vec<BalancePoint>,
    /// The accounts not in all points of their currency, those known the
    /// shortest first.
    pub left_out: Vec<LeftOut>,
    /// The accounts kept by hand that count with their opening balance in
    /// points before their first entry (or before today without any).
    pub assumed: Vec<Assumed>,
}

/// An account that counts in a sum with a balance the user entered, before
/// its first entry ([`BalanceTrace::in_sum`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assumed {
    pub account_id: u64,
    pub balance: Money,
}

/// An account a balance history leaves out before some day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeftOut {
    pub account_id: u64,
    pub currency: Currency,
    /// The first day it counts; `None`: it never does.
    pub since: Option<Date>,
    pub reason: UnknownBalance,
}

/// What the Overview shows of some accounts; see
/// [`Database::overview_figures`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewFigures {
    /// See [`Database::total_balances`].
    pub totals: Result<Vec<Money>, MoneyError>,
    /// See [`Database::balance_history`].
    pub history: Result<BalanceHistory, MoneyError>,
}

impl Database {
    /// What the Overview shows of the given accounts at once: the
    /// [`Self::total_balances`] and the [`Self::balance_history`] by
    /// `period`. Each figure fails on its own, as the separate functions
    /// do. (Income, spending and the change of the balance come from the
    /// report analysis, as in the Reports tab.)
    pub fn overview_figures(&self, account_ids: Option<&[u64]>, period: BalancePeriod, today: Date) -> OverviewFigures {
        OverviewFigures {
            totals: self.total_balances(account_ids),
            history: self.balance_history(account_ids, period, today),
        }
    }

    /// One data point per (currency, period) pair for *every* period from
    /// the first one an account's balance is known in to the last one with
    /// data, including periods without any, whose balance is that of the
    /// period before. Currencies are never mixed: each currency's series is
    /// computed independently. At most the newest [`MAX_BALANCE_POINTS`]
    /// periods per currency.
    ///
    /// A point is the sum of the balances at the end of its period of the
    /// accounts known then ([`Self::balance_traces`]); an account that isn't
    /// is left out, counted in [`BalancePoint::missing`] and named in
    /// [`BalanceHistory::left_out`]. An account is only ever left out before
    /// some day: neighbouring points with the same `missing` are of the same
    /// accounts, and between others the sum differs by an account that joins,
    /// not by money. Pending transactions aren't in a balance and don't
    /// count. Securities accounts count with the total of their newest
    /// statement. Of several accounts, those kept by hand count from the
    /// start ([`BalanceTrace::in_sum`]) and are named in
    /// [`BalanceHistory::assumed`].
    ///
    /// `account_ids` restricts this to the given accounts (`None`: all).
    pub fn balance_history(
        &self,
        account_ids: Option<&[u64]>,
        period: BalancePeriod,
        today: Date,
    ) -> Result<BalanceHistory, MoneyError> {
        let mut by_currency: BTreeMap<Currency, Vec<BalanceTrace>> = BTreeMap::new();
        let traces = self.balance_traces(account_ids, today);
        let several = traces.len() > 1;
        for trace in traces {
            by_currency.entry(trace.currency).or_default().push(trace);
        }
        let mut history = BalanceHistory::default();
        for (currency, traces) in &by_currency {
            add_series(&mut history, *currency, traces, several, period)?;
        }
        history.left_out.sort_by_key(|left_out| std::cmp::Reverse(left_out.since.unwrap_or(Date::MAX)));
        Ok(history)
    }

    /// The balance of the given accounts (`None`: all) at the end of each
    /// day with booked transactions of them, oldest first, for the days it
    /// is known: of all of them that aren't securities accounts (whose value
    /// between two statements isn't known), and only if they share a
    /// currency. Of several accounts, those kept by hand count as in
    /// [`Self::balance_history`]. A day whose bookings aren't all in the balance yet has none,
    /// nor one whose sum is too large.
    pub fn balances_per_day(&self, account_ids: Option<&[u64]>, today: Date) -> Vec<(Date, Money)> {
        let selected: Vec<&Account> =
            self.accounts().filter(|account| account_ids.is_none_or(|ids| ids.contains(&account.id))).collect();
        let several = selected.len() > 1;
        let cash = selected.iter().filter(|account| account.account_type != AccountType::Depot);
        let cash: Vec<u64> = cash.map(|account| account.id).collect();
        let mut traces = self.balance_traces(Some(&cash), today);
        if several {
            traces = traces.into_iter().map(BalanceTrace::in_sum).collect();
        }
        let Some(currency) = traces.first().map(|trace| trace.currency) else { return Vec::new() };
        if traces.iter().any(|trace| trace.currency != currency) {
            return Vec::new();
        }
        let mut days: Vec<Date> = Vec::new();
        for tx in self.transactions.iter().filter(|tx| tx.status.is_booked() && cash.contains(&tx.account_id)) {
            if days.last() != Some(&tx.booking_date) {
                days.push(tx.booking_date);
            }
        }
        days.sort_unstable();
        days.dedup();
        // All accounts' changes in one order, so that each day costs only its
        // own.
        let mut changes: Vec<(Date, i128)> = Vec::new();
        for trace in &traces {
            let mut before = trace.opening();
            for &(day, balance) in trace.ends() {
                changes.push((day, balance - before));
                before = balance;
            }
        }
        changes.sort_unstable_by_key(|(day, _)| *day);
        let mut changes = changes.into_iter().peekable();
        let mut balance: i128 = traces.iter().map(BalanceTrace::opening).sum();
        let mut balances = Vec::with_capacity(days.len());
        for day in days {
            while let Some((_, change)) = changes.next_if(|(changed, _)| *changed <= day) {
                balance += change;
            }
            if let Ok(balance) = Money::from_minor_i128(balance, currency) {
                if traces.iter().all(|trace| trace.is_settled(day)) {
                    balances.push((day, balance));
                }
            }
        }
        balances
    }
}

/// Adds the points of the accounts `traces`, all in `currency`, to `history`,
/// and those they leave out.
fn add_series(
    history: &mut BalanceHistory,
    currency: Currency,
    traces: &[BalanceTrace],
    several: bool,
    period: BalancePeriod,
) -> Result<(), MoneyError> {
    let assumed = |trace: &BalanceTrace| trace.assumed_before().filter(|_| several);
    let first_change = |trace: &BalanceTrace| trace.ends().first().map(|(day, _)| period_key(*day, period));
    let last_change = |trace: &BalanceTrace| trace.ends().last().map(|(day, _)| period_key(*day, period));
    // The period each account starts the line in: that of its first booking if
    // it was always known; `None` if it never is.
    let known_since = |trace: &BalanceTrace| match trace.since {
        KnownSince::Always => first_change(trace),
        KnownSince::Day(day) => Some(period_key(day, period)),
        KnownSince::Never => None,
    };
    // From when on each account counts, if ever.
    let since: Vec<Option<i64>> = traces
        .iter()
        .map(|trace| match trace.since {
            KnownSince::Always => Some(i64::MIN),
            _ if assumed(trace).is_some() => Some(i64::MIN),
            _ => known_since(trace),
        })
        .collect();
    let starts = traces.iter().filter_map(known_since);
    let known = traces.iter().filter(|trace| trace.since != KnownSince::Never);
    let ends = known.flat_map(|trace| [last_change(trace), known_since(trace)]).flatten();
    let series = starts.min().zip(ends.max()).map(|(first, last)| {
        // Only the newest periods: one absurd date (e.g. year 999999) must
        // not make this allocate and draw millions of points.
        (first.max(last.saturating_sub(MAX_BALANCE_POINTS as i64 - 1)), last)
    });
    if let Some((first, last)) = series {
        let len = usize::try_from(last - first + 1).unwrap_or(0);
        let mut balances = vec![0i128; len];
        let mut missing = vec![0u32; len];
        for (trace, since) in traces.iter().zip(&since) {
            let mut ends = trace.ends().iter().peekable();
            let mut balance = trace.opening();
            for (key, (sum, missing)) in (first..=last).zip(balances.iter_mut().zip(&mut missing)) {
                while let Some((_, end)) = ends.next_if(|(day, _)| period_key(*day, period) <= key) {
                    balance = *end;
                }
                match since {
                    Some(since) if key >= *since => *sum += balance,
                    _ => *missing += 1,
                }
            }
        }
        for (key, (balance, missing)) in (first..=last).zip(balances.into_iter().zip(missing)) {
            history.points.push(BalancePoint {
                period_start: period_start(key, period),
                balance: Money::from_minor_i128(balance, currency)?,
                missing,
            });
        }
    }
    for (trace, since) in traces.iter().zip(&since) {
        let Some(reason) = trace.reason else { continue };
        if let Some(balance) = assumed(trace) {
            // Only where it counts before it is known.
            if series.is_some_and(|(first, _)| known_since(trace).is_some_and(|since| since > first)) {
                let balance = Money::from_minor_i128(balance, currency)?;
                history.assumed.push(Assumed { account_id: trace.account_id, balance });
            }
            continue;
        }
        // What only starts the line is no gap in it, unless more is there
        // that can't be shown.
        let starts_it = series.is_some_and(|(first, _)| since.is_some_and(|since| since <= first));
        if starts_it && matches!(reason, UnknownBalance::NoHistory | UnknownBalance::NoStatement) {
            continue;
        }
        let since = match trace.since {
            KnownSince::Day(day) => Some(day),
            KnownSince::Always | KnownSince::Never => None,
        };
        history.left_out.push(LeftOut { account_id: trace.account_id, currency, since, reason });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
