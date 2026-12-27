/* balance_history.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The balance of some accounts over time, for the chart: each account's past
//! is from [`crate::known_balance`], and one isn't in it before it is known.

use std::collections::BTreeMap;

use crate::database::{period_key, period_start};
use crate::known_balance::{BalanceTrace, KnownSince, UnknownBalance};
use crate::{BalancePeriod, BalancePoint, Currency, Database, Date, Money, MoneyError, MAX_BALANCE_POINTS};

/// The balance of some accounts over time; see [`Database::balance_history`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BalanceHistory {
    /// By currency, then by period, without a gap.
    pub points: Vec<BalancePoint>,
    /// The accounts not in all points of their currency, those known the
    /// shortest first.
    pub left_out: Vec<LeftOut>,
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
    /// statement.
    ///
    /// `account_ids` restricts this to the given accounts (`None`: all).
    pub fn balance_history(
        &self,
        account_ids: Option<&[u64]>,
        period: BalancePeriod,
        today: Date,
    ) -> Result<BalanceHistory, MoneyError> {
        let mut by_currency: BTreeMap<Currency, Vec<BalanceTrace>> = BTreeMap::new();
        for trace in self.balance_traces(account_ids, today) {
            by_currency.entry(trace.currency).or_default().push(trace);
        }
        let mut history = BalanceHistory::default();
        for (currency, traces) in &by_currency {
            add_series(&mut history, *currency, traces, period)?;
        }
        history.left_out.sort_by_key(|left_out| std::cmp::Reverse(left_out.since.unwrap_or(Date::MAX)));
        Ok(history)
    }
}

/// Adds the points of the accounts `traces`, all in `currency`, to `history`,
/// and those they leave out.
fn add_series(
    history: &mut BalanceHistory,
    currency: Currency,
    traces: &[BalanceTrace],
    period: BalancePeriod,
) -> Result<(), MoneyError> {
    // From when on each account counts; one that was always there starts no
    // series before its first booking.
    let since: Vec<Option<i64>> = traces
        .iter()
        .map(|trace| match trace.since {
            KnownSince::Always => Some(i64::MIN),
            KnownSince::Day(day) => Some(period_key(day, period)),
            KnownSince::Never => None,
        })
        .collect();
    let first_change = |trace: &BalanceTrace| trace.ends().first().map(|(day, _)| period_key(*day, period));
    let starts = traces.iter().zip(&since).filter_map(|(trace, since)| match since {
        Some(i64::MIN) => first_change(trace),
        since => *since,
    });
    let last_change = |trace: &BalanceTrace| trace.ends().last().map(|(day, _)| period_key(*day, period));
    let known = || traces.iter().zip(&since).filter_map(|(trace, since)| Some((trace, (*since)?)));
    let ends =
        known().flat_map(|(trace, since)| last_change(trace).into_iter().chain((since != i64::MIN).then_some(since)));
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
