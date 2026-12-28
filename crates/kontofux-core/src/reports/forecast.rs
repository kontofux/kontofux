/* forecast.rs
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

// The forecast for the end of the current period (design:
// docs/architecture.md, "Reports engine"), over the scope's accounts money is spent
// from: checking, credit card and cash accounts (a savings account's or a
// loan's balance isn't money for this month).
//
// - Now: their booked balances plus their pending entries (also those the
//   bank dates ahead, up to the period's end: they count on today, see
//   `Analysis`). Those dated later are listed (`Forecast::ahead`) but not
//   counted: the money is still there when the period ends.
// - Still due: the next payments of reliable recurring series (active,
//   confidence at least 60) up to the period's end, a late one for at most
//   `MAX_LATE_DAYS` after its day (a yearly series stays active for half a
//   year, but its payment isn't expected any day all that time). A payment
//   already booked moved the series' next date past it, so it isn't counted
//   twice. In salary periods the salary itself starts the next period and
//   is left out; transfers between two of these accounts don't change
//   their total and are left out too.
// - Everyday money out: per complete period (those `reports::usual` looks
//   at, at least three) the net money out of these accounts that isn't a
//   confident series' payment (also of one that ended), the salary or
//   money moved to or from savings (one large transfer says nothing about
//   the days left), scaled to the days left; the median is expected, the
//   quartiles give the range. Yearly payments aren't spread here: they are
//   due on their day.
// - Per day: what is left after the payments still due, divided by the
//   days until the period ends (today included), never below zero; money
//   coming in later can't be spent before it arrives, so no day before it
//   may drop below zero either. Only with a checking account.
//
// With fewer than three complete periods there is no estimate of everyday
// spending: only the payments still due. While the salary is overdue the
// period has no end to forecast.

use super::aggregate::money;
use super::aggregate::Filter;
use super::analysis::{Analysis, Counterpart, Row, NONE};
use super::model::{Cadence, Direction, PeriodMode, SeriesKey};
use super::periods::Period;
use super::recurring::MIN_FORECAST_CONFIDENCE;
use super::scope::ReportScope;
use super::stats::{div_round, quantile};
use super::usual::typical;
use crate::known_balance::{BalanceTrace, KnownSince};
use crate::{AccountType, Currency, Date, Money, MoneyError};

/// The chart covers at most this many days of a period.
const MAX_CHART_DAYS: i64 = 400;

/// A forecast for the end of the current period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forecast {
    pub currency: Currency,
    /// The current period's last day.
    pub period_end: Date,
    /// Days after today until the period's end.
    pub days_left: i64,
    /// The accounts' booked balances plus pending entries dated up to the
    /// period's end.
    pub balance_now: Money,
    /// Payments of recurring series still due by the period's end, by date.
    pub due: Vec<DuePayment>,
    /// Their money in.
    pub due_in: Money,
    /// Their money out, as a magnitude.
    pub due_out: Money,
    /// Entries the bank already dates after the period's end, booked or not, by
    /// date; in no amount here.
    pub ahead: Vec<AheadPayment>,
    /// The salary is late: the period has no end to forecast.
    pub salary_overdue: bool,
    /// The expected end, with at least three complete periods of history and
    /// a salary that isn't late.
    pub projection: Option<Projection>,
    /// The balance at the end of each day of the period so far (at most
    /// the last 400), oldest first, the last one today's.
    pub actual: Vec<ForecastDay>,
}

/// One payment of a recurring series still due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuePayment {
    /// When it is expected; before today if it is late.
    pub date: Date,
    /// Signed: money in above zero.
    pub amount: Money,
    pub name: String,
    pub category: Option<u64>,
    pub cadence: Cadence,
    /// Its series.
    pub key: SeriesKey,
}

/// An entry the bank already shows for a day after the period's end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AheadPayment {
    pub transaction: u64,
    pub date: Date,
    /// Signed: money in above zero.
    pub amount: Money,
    /// The counterparty as the bank wrote it; may be empty.
    pub name: String,
    /// It is booked: the booked balance has it already (`balance_now` too).
    pub booked: bool,
}

/// The expected end of the period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projection {
    /// Now plus payments due minus usual everyday spending.
    pub expected_end: Money,
    /// With everyday spending as in the more expensive periods (upper
    /// quartile).
    pub low_end: Money,
    /// With everyday spending as in the cheaper periods (lower quartile).
    pub high_end: Money,
    /// Usual everyday money out over the days left (median).
    pub everyday_out: Money,
    /// About how much can be spent per day until the period ends (today
    /// included) after the payments still due, without dropping below
    /// zero before money due in arrives; never negative. Only with a
    /// checking account.
    pub per_day: Option<Money>,
    /// How many complete periods the estimate is from (3 to 12).
    pub periods: usize,
    /// From today (the balance now) to the period's end, one per day
    /// (none beyond 400 days).
    pub days: Vec<ProjectedDay>,
}

/// By how much the balance is expected to fall below zero before the
/// period ends (see [`Forecast::shortfall`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortfall {
    /// The lowest expected balance's distance below zero (above zero).
    pub amount: Money,
    /// The first day the expected balance is below zero.
    pub date: Date,
}

impl Forecast {
    /// Whether the balance is expected to drop below zero before the
    /// period ends (in salary periods: before the next salary), and by how
    /// much at its lowest. With a projection that is its expected
    /// (median) balance day by day; without one, the balance now with the
    /// payments still due, by date (late ones count today). `None` while
    /// the salary is overdue: the period has no end to look ahead to.
    pub fn shortfall(&self) -> Option<Shortfall> {
        if self.salary_overdue {
            return None;
        }
        let today = self.actual.last().map_or(self.period_end, |day| day.date);
        let balances: Vec<(Date, i128)> = match &self.projection {
            Some(projection) if !projection.days.is_empty() => {
                projection.days.iter().map(|day| (day.date, i128::from(day.expected.minor()))).collect()
            }
            Some(projection) => vec![(self.period_end, i128::from(projection.expected_end.minor()))],
            None => {
                let mut balance = i128::from(self.balance_now.minor());
                let mut balances = vec![(today, balance)];
                for payment in &self.due {
                    balance += i128::from(payment.amount.minor());
                    balances.push((payment.date.max(today), balance));
                }
                balances
            }
        };
        let date = balances.iter().find(|(_, balance)| *balance < 0)?.0;
        let lowest = balances.iter().map(|(_, balance)| *balance).min()?;
        let amount = i64::try_from(-lowest).ok()?;
        Some(Shortfall { amount: Money::from_minor(amount, self.currency), date })
    }
}

/// The balance on one day of the period so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForecastDay {
    pub date: Date,
    pub balance: Money,
}

/// The expected balance at the end of one day still to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectedDay {
    pub date: Date,
    pub expected: Money,
    pub low: Money,
    pub high: Money,
}

/// What a forecast in one scope counts.
pub(super) struct Accounts<'a> {
    /// Per account index: in the scope and money is spent from it.
    pub(super) spendable: Vec<bool>,
    /// Per account index: a transfer to it stays among them. More than
    /// `spendable` only where one of several copies of an account counts.
    pub(super) among: Vec<bool>,
    pub(super) has_checking: bool,
    pub(super) currency: Currency,
    /// The scope's accounts, currency and periods.
    pub(super) filter: Filter<'a>,
}

/// What everyday spending was per complete period: money out and days.
pub(super) struct EverydayRates {
    rates: Vec<(i128, i128)>,
    /// How many periods that are.
    pub(super) periods: usize,
}

impl EverydayRates {
    /// What is spent in `days` days: as in cheaper periods (lower quartile),
    /// as usual (median) and as in dearer ones (upper quartile).
    pub(super) fn spent(&self, days: i64) -> (i128, i128, i128) {
        let mut spent: Vec<i128> =
            self.rates.iter().map(|&(out, period)| div_round(out * i128::from(days), period)).collect();
        let mut at = |permille| quantile(&mut spent, permille).unwrap_or(0);
        (at(250), at(500), at(750))
    }
}

impl Analysis {
    /// The forecast for the end of the current period of `scope`; `None`
    /// if the scope has no checking, credit card or cash account.
    pub fn forecast(&self, scope: ReportScope) -> Result<Option<Forecast>, MoneyError> {
        let Some(accounts) = self.forecast_accounts(scope) else { return Ok(None) };
        let currency = accounts.currency;
        let today = self.today;
        let plan = accounts.filter.plan;
        let index = plan.periods.len().saturating_sub(1);
        let period = plan.periods[index];
        let days_left = today.days_until(period.end).max(0);
        let salary_overdue = plan.next_salary.is_some_and(|next| next.overdue);

        let balance_now = self.balance_now(&accounts);
        let due = self.due_payments(&accounts, period.end)?;
        let due_in: i128 = due.iter().map(|p| i128::from(p.amount.minor())).filter(|&a| a > 0).sum();
        let due_out: i128 = due.iter().map(|p| i128::from(p.amount.minor())).filter(|&a| a < 0).map(|a| -a).sum();

        let projection =
            if salary_overdue { None } else { self.projection(&accounts, index, days_left, balance_now, &due)? };
        Ok(Some(Forecast {
            currency,
            period_end: period.end,
            days_left,
            balance_now: money(balance_now, currency)?,
            due_in: money(due_in, currency)?,
            due_out: money(due_out, currency)?,
            due,
            ahead: self.ahead_payments(&accounts),
            salary_overdue,
            projection,
            actual: self.actual_balances(&accounts, period.start, balance_now)?,
        }))
    }

    /// The accounts of `scope` money is spent from; `None` without any.
    pub(super) fn forecast_accounts(&self, scope: ReportScope) -> Option<Accounts<'_>> {
        let filter = self.filter(scope);
        let mut accounts = Accounts {
            spendable: vec![false; self.accounts.len()],
            among: Vec::new(),
            has_checking: false,
            currency: filter.currency,
            filter,
        };
        for (index, info) in self.account_info.iter().enumerate() {
            let Some(info) = info.filter(|_| accounts.filter.mask[index]) else { continue };
            if matches!(info.account_type, AccountType::Checking | AccountType::CreditCard | AccountType::Cash) {
                accounts.spendable[index] = true;
                accounts.has_checking |= info.account_type == AccountType::Checking;
            }
        }
        accounts.among.clone_from(&accounts.spendable);
        accounts.spendable.contains(&true).then_some(accounts)
    }

    /// The accounts' booked balances plus their pending entries.
    pub(super) fn balance_now(&self, accounts: &Accounts) -> i128 {
        let booked: i128 = self
            .account_info
            .iter()
            .enumerate()
            .filter_map(|(index, info)| info.filter(|_| accounts.spendable[index]))
            .filter(|info| info.balance.currency() == accounts.currency)
            .map(|info| i128::from(info.balance.minor()))
            .sum();
        let pending: i128 = self
            .rows
            .iter()
            .filter(|row| row.pending && self.counts_now(row, accounts))
            .map(|row| i128::from(row.amount))
            .sum();
        booked + pending
    }

    /// Whether `row` has changed the balance, or will by the period's end.
    fn counts_now(&self, row: &Row, accounts: &Accounts) -> bool {
        let ahead = row.pending && row.booked > accounts.filter.end();
        !ahead && self.counts(row.account, row.currency, accounts)
    }

    /// The entries dated after the period's end.
    pub(super) fn ahead_rows<'a>(&'a self, accounts: &'a Accounts) -> impl Iterator<Item = &'a Row> + 'a {
        let ahead = self.rows_between(self.today, self.today).iter().filter(|row| row.booked > accounts.filter.end());
        ahead
            .filter(|row| self.counts(row.account, row.currency, accounts) && !self.internal(row.counterpart, accounts))
    }

    /// The entries dated after the period's end, by date.
    fn ahead_payments(&self, accounts: &Accounts) -> Vec<AheadPayment> {
        let mut ahead: Vec<AheadPayment> = self
            .ahead_rows(accounts)
            .map(|row| AheadPayment {
                transaction: row.transaction,
                date: row.booked,
                amount: Money::from_minor(row.amount, row.currency),
                name: self.ahead.get(&row.transaction).cloned().unwrap_or_default(),
                booked: !row.pending,
            })
            .collect();
        ahead.sort_by_key(|payment| (payment.date, payment.transaction));
        ahead
    }

    pub(super) fn counts(&self, account: u32, currency: Currency, accounts: &Accounts) -> bool {
        accounts.spendable[account as usize] && currency == accounts.currency
    }

    /// As [`Self::counts`], for what an account has with its bank, whichever
    /// copy of it that was found on.
    pub(super) fn counts_at_bank(&self, account: u32, currency: Currency, accounts: &Accounts) -> bool {
        accounts.among[account as usize] && currency == accounts.currency
    }

    /// Whether the forecast counts on series `index` for the accounts:
    /// reliable, not the salary of salary periods, not between two of
    /// the accounts.
    fn projects(&self, index: usize, accounts: &Accounts) -> bool {
        let detected = &self.recurring[index];
        let series = &detected.series;
        let plan = accounts.filter.plan;
        let salary_periods = plan.mode == PeriodMode::Salary && plan.next_salary.is_some();
        series.is_reliable()
            && self.counts_at_bank(detected.account, detected.currency(), accounts)
            && !(series.salary && salary_periods)
            && !self.internal(detected.counterpart, accounts)
    }

    /// Whether a transfer to or from `counterpart` stays among the
    /// accounts (and so doesn't change their total).
    pub(super) fn internal(&self, counterpart: Counterpart, accounts: &Accounts) -> bool {
        let account = counterpart.account();
        account != NONE && accounts.among[account as usize]
    }

    /// The payments of projected series due by `end`, by date, without
    /// those too late to be waited for.
    fn due_payments(&self, accounts: &Accounts, end: Date) -> Result<Vec<DuePayment>, MoneyError> {
        let mut due: Vec<DuePayment> = self.series_due(accounts, end)?.into_iter().map(|(_, due)| due).collect();
        due.sort_by(|a, b| (a.date, &a.name).cmp(&(b.date, &b.name)));
        Ok(due)
    }

    /// As [`Self::due_payments`], each with the index of its series, in no
    /// order.
    pub(super) fn series_due(&self, accounts: &Accounts, end: Date) -> Result<Vec<(usize, DuePayment)>, MoneyError> {
        let mut due = Vec::new();
        for (index, detected) in self.recurring.iter().enumerate() {
            if !self.projects(index, accounts) {
                continue;
            }
            let series = &detected.series;
            let magnitude = series.expected_amount;
            let amount = match series.key.direction {
                Direction::In => magnitude,
                Direction::Out => magnitude.checked_neg()?,
            };
            due.extend(detected.due(self.today, end).map(|date| {
                let payment = DuePayment {
                    date,
                    amount,
                    name: series.name.clone(),
                    category: series.category,
                    cadence: series.cadence,
                    key: series.key.clone(),
                };
                (index, payment)
            }));
        }
        Ok(due)
    }

    /// The expected end from the history before period `index`; `None`
    /// with fewer than three complete periods.
    fn projection(
        &self,
        accounts: &Accounts,
        index: usize,
        days_left: i64,
        balance_now: i128,
        due: &[DuePayment],
    ) -> Result<Option<Projection>, MoneyError> {
        let history = accounts.filter.complete_before(index);
        let currency = accounts.currency;
        let left = i128::from(days_left);
        let everyday: Vec<i128> = history
            .iter()
            .map(|period| {
                div_round(self.everyday_out(accounts, period, |_| false) * left, i128::from(period.days().max(1)))
            })
            .collect();
        let Some(usual) = typical(&everyday) else { return Ok(None) };
        let mut everyday = everyday[everyday.len().saturating_sub(usual.periods)..].to_vec();
        let (Some(low_out), Some(median_out), Some(high_out)) =
            (quantile(&mut everyday, 250), quantile(&mut everyday, 500), quantile(&mut everyday, 750))
        else {
            return Ok(None);
        };
        let due_net: i128 = due.iter().map(|p| i128::from(p.amount.minor())).sum();
        let base = balance_now + due_net;
        let per_day = accounts.has_checking.then(|| {
            let due: Vec<(Date, i128)> = due.iter().map(|p| (p.date, i128::from(p.amount.minor()))).collect();
            spendable_per_day(balance_now, &due, self.today, days_left)
        });

        let mut days = Vec::new();
        if days_left <= MAX_CHART_DAYS {
            let mut due_so_far = 0i128;
            let mut payments = due.iter().peekable();
            for offset in 0..=days_left {
                let date = self.today.add_days(offset);
                // Late payments (and those due today) show from tomorrow.
                while offset > 0 && payments.peek().is_some_and(|p| p.date <= date) {
                    due_so_far += payments.next().map_or(0, |p| i128::from(p.amount.minor()));
                }
                let spent = |total: i128| if left == 0 { 0 } else { div_round(total * i128::from(offset), left) };
                let balance = balance_now + due_so_far;
                days.push(ProjectedDay {
                    date,
                    expected: money(balance - spent(median_out), currency)?,
                    low: money(balance - spent(high_out), currency)?,
                    high: money(balance - spent(low_out), currency)?,
                });
            }
        }
        Ok(Some(Projection {
            expected_end: money(base - median_out, currency)?,
            low_end: money(base - high_out, currency)?,
            high_end: money(base - low_out, currency)?,
            everyday_out: money(median_out, currency)?,
            per_day: per_day.map(|amount| money(amount, currency)).transpose()?,
            periods: usual.periods,
            days,
        }))
    }

    /// The everyday money out of `period`, without the payments that are
    /// `planned`; never below zero: an odd period with more money in than
    /// out doesn't promise money for the days left.
    fn everyday_out(&self, accounts: &Accounts, period: &Period, planned: impl Fn(&Row) -> bool) -> i128 {
        self.rows_between(period.start, period.end)
            .iter()
            .filter(|row| self.counts(row.account, row.currency, accounts) && !row.salary)
            .filter(|row| !self.moves_savings(row))
            .filter(|row| {
                // Confident series' payments are due payments, not everyday
                // ones (also when they ended: they won't come again);
                // transfers among the accounts cancel.
                let recurring = row.series != NONE
                    && self.recurring[row.series as usize].series.confidence >= MIN_FORECAST_CONFIDENCE;
                !(recurring || planned(row)) || self.internal(row.counterpart, accounts)
            })
            .map(|row| -i128::from(row.amount))
            .sum::<i128>()
            .max(0)
    }

    /// The everyday spending of the periods before period `index`, over the
    /// ones `reports::usual` picks for the next `days` days; `None` with fewer
    /// than three complete ones.
    pub(super) fn everyday_rates(&self, accounts: &Accounts, index: usize, days: i64) -> Option<EverydayRates> {
        let mut rates: Vec<(i128, i128)> = accounts
            .filter
            .complete_before(index)
            .iter()
            .map(|period| {
                let planned = |row: &Row| self.planned.regular.contains(&row.transaction);
                (self.everyday_out(accounts, period, planned), i128::from(period.days().max(1)))
            })
            .collect();
        let scaled: Vec<i128> = rates.iter().map(|(out, period)| div_round(out * i128::from(days), *period)).collect();
        let usual = typical(&scaled)?;
        rates.drain(..rates.len().saturating_sub(usual.periods));
        Some(EverydayRates { rates, periods: usual.periods })
    }

    /// The accounts' balance at the end of each day from `start` (at most
    /// 400 days back), or from the first day all of them are known on
    /// (`crate::known_balance`, those kept by hand as in the balance
    /// history), to today's, which is `now`. A pending entry counts
    /// from its day on.
    fn actual_balances(&self, accounts: &Accounts, start: Date, now: i128) -> Result<Vec<ForecastDay>, MoneyError> {
        let today = self.today;
        let shown = self.traces.iter().enumerate().filter_map(|(index, trace)| {
            trace.as_ref().filter(|trace| accounts.spendable[index] && trace.currency == accounts.currency)
        });
        // One kept by hand counts before its first entry, too, but as in the
        // chart it starts no line then.
        let first_known = shown.clone().map(|trace| match trace.since {
            KnownSince::Always => Date::MIN,
            KnownSince::Day(day) => day,
            KnownSince::Never => today,
        });
        let first_known = first_known.min().unwrap_or(today);
        let traces: Vec<BalanceTrace> = shown.map(|trace| trace.clone().in_sum()).collect();
        let start = start.max(today.add_days(-(MAX_CHART_DAYS - 1))).max(first_known).min(today);
        let pending = |row: &&Row| row.pending && self.counts_now(row, accounts);
        let earlier = self.rows_between(Date::MIN, start.add_days(-1));
        let mut provisional: i128 = earlier.iter().filter(pending).map(|row| i128::from(row.amount)).sum();
        let mut balances = Vec::with_capacity(usize::try_from(start.days_until(today) + 1).unwrap_or(0));
        for offset in 0..start.days_until(today) {
            let date = start.add_days(offset);
            let rows = self.rows_between(date, date);
            provisional += rows.iter().filter(pending).map(|row| i128::from(row.amount)).sum::<i128>();
            let booked: Option<i128> = traces.iter().map(|trace| trace.at_end_of(date)).sum();
            // An account is known from some day on, so no day is left out
            // after the first one that isn't.
            if let Some(booked) = booked {
                balances.push(ForecastDay { date, balance: money(booked + provisional, accounts.currency)? });
            }
        }
        balances.push(ForecastDay { date: today, balance: money(now, accounts.currency)? });
        Ok(balances)
    }
}

/// About how much can be spent each day from today to `days_left` days
/// later without the balance (`balance_now` plus the payments `due`, by
/// date) dropping below zero on any of them; never negative. At the end
/// it is what is left after the payments due over the days, today
/// included; money coming in later (a salary in calendar months) can't be
/// spent before it arrives, so earlier days can bound it lower.
pub(super) fn spendable_per_day(balance_now: i128, due: &[(Date, i128)], today: Date, days_left: i64) -> i128 {
    let mut balance = balance_now;
    let mut payments = due.iter().peekable();
    let mut per_day: Option<i128> = None;
    for offset in 0..=days_left.max(0) {
        let date = today.add_days(offset);
        // Late payments count today.
        while let Some((_, amount)) = payments.next_if(|(day, _)| *day <= date) {
            balance += amount;
        }
        let here = balance.max(0) / i128::from(offset + 1);
        per_day = Some(per_day.map_or(here, |lowest| lowest.min(here)));
    }
    per_day.unwrap_or(0)
}

#[cfg(test)]
mod tests;
