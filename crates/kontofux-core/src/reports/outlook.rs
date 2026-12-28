/* outlook.rs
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

// The forecast over the current and the next period (design:
// docs/architecture.md, "Reports engine"): whether the money at hand and the
// next salary cover what has to be paid, day by day, over the accounts money
// is spent from (`forecast`, which has the parts it is made from).
//
// - It starts from the balance now. Entries the bank dates after
//   the current period count on their day (one booked is in the balance).
// - Payments to come, each once: those the user ordered (`planned`), those
//   of reliable recurring series that aren't one of these, and in salary
//   periods the salary, which starts the next period. A late payment counts
//   today. What stays among the accounts is left out.
// - The bills of a credit card the user said how it is paid (`card_bills`).
//   Its own balance is no money at hand then.
// - A salary that is late is assumed for the next banking day, and the
//   lowest balance without it is given too.
// - Everyday spending goes on at the usual rate per day (see `forecast`), so
//   its range widens with the days. With fewer than three complete periods
//   there is none, and the balances are those of the payments alone.
// - An account kept twice counts once: the copy its bank was asked for last.

use super::aggregate::money;
use super::alerts::Attention;
use super::analysis::ScopePlan;
use super::forecast::{spendable_per_day, Accounts, AheadPayment, ForecastDay, ProjectedDay, Shortfall};
use super::model::{Cadence, Direction, SeriesKey};
use super::planned::{Certainty, PlannedSource};
use super::scope::ReportScope;
use super::{Analysis, Period};
use crate::{AccountType, Date, HeldKind, Money, MoneyError, StandingOrderPeriod, Timestamp};

/// The first days of the next period looked at on their own: rent and other
/// bills are due then.
const START_DAYS: i64 = 7;

/// What the current and the next period are expected to bring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outlook {
    /// The accounts' booked balances plus pending entries dated up to the
    /// current period's end.
    pub balance_now: Money,
    /// The balance at the end of each day of the current period so far (at
    /// most the last 400), oldest first, the last one today's.
    pub actual: Vec<ForecastDay>,
    /// The current period from today on, and the next one.
    pub periods: [OutlookPeriod; 2],
    /// The lowest balance of the next period's first week.
    pub start_of_next: LowPoint,
    /// Every payment to come, by the day it counts on, money in before money
    /// out.
    pub payments: Vec<ExpectedPayment>,
    /// Entries the bank dates after the current period that no figure counts:
    /// booked ones are in the balance already, pending ones come after the
    /// next period.
    pub ahead: Vec<AheadPayment>,
    /// The expected balance at the end of each day, from today to the next
    /// period's last.
    pub days: Vec<ProjectedDay>,
    /// How many complete periods the everyday spending is estimated from;
    /// `None` with fewer than three: only payments are counted then.
    pub everyday_from: Option<usize>,
    /// About how much can be spent per day until the current period ends,
    /// today included, after the payments due by then, without dropping below
    /// zero before money due in arrives; never negative. Only with a checking
    /// account and an estimate, and not while the salary is late: the period
    /// may end later than assumed.
    pub per_day: Option<Money>,
    /// The salary is late.
    pub late_salary: Option<LateSalary>,
    /// The banks' lists the payments come from.
    pub lists: Vec<BankList>,
    /// A bank was asked for a list and never gave one.
    pub list_missing: bool,
    /// The bills that come after the next period.
    pub later_bills: Vec<LaterBill>,
}

/// The first bill of a credit card no figure of an [`Outlook`] has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaterBill {
    /// The card's name.
    pub card: String,
    /// What is bought after this day is on it.
    pub bought_after: Date,
    pub debit: Date,
}

/// A period of an [`Outlook`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutlookPeriod {
    /// Its first day; for the current one that of the whole period.
    pub start: Date,
    /// Its last day, inclusive.
    pub end: Date,
    pub lowest: LowPoint,
    /// The balance at its end: expected, and with everyday spending as in
    /// dearer and in cheaper periods.
    pub expected_end: Money,
    pub low_end: Money,
    pub high_end: Money,
    /// Its payments' money in, and out as a magnitude.
    pub coming_in: Money,
    pub going_out: Money,
}

/// The forecast of one of several accounts, over the periods of them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountOutlook {
    pub account: u64,
    pub periods: [OutlookPeriod; 2],
}

impl Outlook {
    /// The first period in which the balance is expected to drop below zero,
    /// as the warning it is.
    pub fn shortfall(&self) -> Option<Attention> {
        let [current, next] = self.periods.map(|period| period.lowest.shortfall());
        current.map(Attention::Shortfall).or(next.map(Attention::NextShortfall))
    }

    /// The payments counted in the current (0) or the next (1) period.
    pub fn payments_in(&self, period: usize) -> &[ExpectedPayment] {
        let today = self.actual.last().map_or(self.periods[0].start, |day| day.date);
        let split = self.payments.partition_point(|payment| payment.date.max(today) < self.periods[1].start);
        let (current, next) = self.payments.split_at(split);
        if period == 0 {
            current
        } else {
            next
        }
    }
}

/// The lowest expected balance of some days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowPoint {
    /// The first day with it.
    pub date: Date,
    /// At the end of that day.
    pub balance: Money,
    /// The first day that ends below zero.
    pub below_zero_from: Option<Date>,
}

impl LowPoint {
    /// Whether the balance drops below zero, and by how much at its lowest.
    pub fn shortfall(&self) -> Option<Shortfall> {
        let date = self.below_zero_from?;
        Some(Shortfall { amount: self.balance.checked_abs().ok()?, date })
    }
}

/// A salary that didn't come on its day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LateSalary {
    pub expected: Date,
    /// The day it is counted on instead.
    pub assumed: Date,
    /// The lowest balance of both periods if it doesn't come; `None` if it
    /// isn't paid to one of the accounts.
    pub without: Option<LowPoint>,
}

/// A payment to come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPayment {
    /// Its day; before today if it is late, and counted today then.
    pub date: Date,
    /// Signed: money in above zero.
    pub amount: Money,
    /// Who it goes to or comes from; may be empty.
    pub name: String,
    pub account: u64,
    pub source: ExpectedSource,
    pub certainty: Certainty,
    /// The balance expected after it.
    pub balance_after: Money,
}

/// Where an [`ExpectedPayment`] is known from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedSource {
    /// A pending entry the bank dates after the current period.
    Entry { transaction: u64 },
    /// A transfer on a later date.
    ScheduledTransfer,
    /// A standing order that runs every `cycle` weeks or months.
    StandingOrder { period: StandingOrderPeriod, cycle: u8 },
    /// An order sent with Kontofux, by id, that the balance doesn't show yet.
    Order(u64),
    /// A recurring payment.
    Recurring { key: SeriesKey, cadence: Cadence },
    /// The bill of the credit card `card` (its account) of the day
    /// `statement`: what is on it so far, and what the card usually spends
    /// until then (zero once that day is over); neither below zero.
    CardBill { card: u64, statement: Date, so_far: Money, until_then: Money },
    /// The salary that starts the next period.
    Salary,
}

/// A list of the orders a bank holds, as last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankList {
    pub account: u64,
    pub kind: HeldKind,
    pub at: Timestamp,
    /// Whether it shows all the bank holds.
    pub complete: bool,
    /// Whether an order sent since, or a restore, may have changed it, or
    /// reading a newer one failed.
    pub outdated: bool,
}

/// Everyday money out over some days.
type Spent = (i128, i128, i128);

impl Analysis {
    /// The outlook of `scope` over the current and the next period; `None`
    /// if the scope has no checking, credit card or cash account.
    pub fn outlook(&self, scope: ReportScope) -> Result<Option<Outlook>, MoneyError> {
        self.outlook_accounts(scope, None).map(|accounts| self.outlook_of(&accounts)).transpose()
    }

    /// The outlook of each checking account of `scope` on its own, over the
    /// periods of `scope`: a sum can hide that one of them runs dry. None if
    /// the outlook of `scope` is that of one account anyway.
    pub fn account_outlooks(&self, scope: ReportScope) -> Result<Vec<AccountOutlook>, MoneyError> {
        let Some(all) = self.outlook_accounts(scope, None) else { return Ok(Vec::new()) };
        if all.spendable.iter().filter(|spendable| **spendable).count() < 2 {
            return Ok(Vec::new());
        }
        let mut outlooks = Vec::new();
        for (index, &account) in self.accounts.iter().enumerate().filter(|(index, _)| all.spendable[*index]) {
            let checking = self.account_info[index].is_some_and(|info| info.account_type == AccountType::Checking);
            let plan = Some(all.filter.plan).filter(|_| checking);
            let Some(plan) = plan else { continue };
            let Some(accounts) = self.outlook_accounts(ReportScope::Account(account), Some(plan)) else { continue };
            outlooks.push(AccountOutlook { account, periods: self.outlook_of(&accounts)?.periods });
        }
        Ok(outlooks)
    }

    fn outlook_of(&self, accounts: &Accounts) -> Result<Outlook, MoneyError> {
        let currency = accounts.currency;
        let today = self.today;
        let plan = accounts.filter.plan;
        let index = plan.periods.len().saturating_sub(1);
        let start = plan.periods[index].start;
        let next = plan.next;
        let current_end = next.start.add_days(-1);
        let days_until = |day: Date| today.days_until(day).max(0);
        let horizon = days_until(next.end);

        let balance_now = self.balance_now(accounts);
        let mut payments = self.expected_payments(accounts, &next)?;
        // Money in first: no payment shows a balance the day doesn't end with.
        payments.sort_by(|a, b| {
            let order = |p: &ExpectedPayment| (p.date.max(today), p.amount.is_negative(), p.date);
            order(a).cmp(&order(b)).then_with(|| a.name.cmp(&b.name))
        });

        let everyday = self.everyday_rates(accounts, index, horizon);
        let spent = |day: i64| -> Spent { everyday.as_ref().map_or((0, 0, 0), |everyday| everyday.spent(day)) };
        let mut balance = balance_now;
        for payment in &mut payments {
            balance += i128::from(payment.amount.minor());
            let (_, usual, _) = spent(days_until(payment.date));
            payment.balance_after = money(balance - usual, currency)?;
        }

        let on_day: Vec<(Date, i128)> =
            payments.iter().map(|p| (p.date.max(today), i128::from(p.amount.minor()))).collect();
        let mut days = Vec::with_capacity(usize::try_from(horizon + 1).unwrap_or(0));
        let mut coming = on_day.iter().peekable();
        let mut balance = balance_now;
        for offset in 0..=horizon {
            let date = today.add_days(offset);
            while let Some((_, amount)) = coming.next_if(|(day, _)| *day <= date) {
                balance += amount;
            }
            let (least, usual, most) = spent(offset);
            days.push(ProjectedDay {
                date,
                expected: money(balance - usual, currency)?,
                low: money(balance - most, currency)?,
                high: money(balance - least, currency)?,
            });
        }

        let low_point = |from: Date, to: Date| {
            let first = days[0];
            lowest(days.iter().filter(|day| (from..=to).contains(&day.date)).map(|day| (day.date, day.expected)))
                .unwrap_or(LowPoint { date: first.date, balance: first.expected, below_zero_from: None })
        };
        let sum = |from: Date, to: Date, coming_in: bool| {
            let of_period =
                on_day.iter().filter(|(day, amount)| (from..=to).contains(day) && (*amount > 0) == coming_in);
            money(of_period.map(|(_, amount)| amount.abs()).sum(), currency)
        };
        let period = |start: Date, end: Date| -> Result<OutlookPeriod, MoneyError> {
            let last = days[usize::try_from(days_until(end)).unwrap_or(0).min(days.len() - 1)];
            Ok(OutlookPeriod {
                start,
                end,
                lowest: low_point(start, end),
                expected_end: last.expected,
                low_end: last.low,
                high_end: last.high,
                coming_in: sum(start, end, true)?,
                going_out: sum(start, end, false)?,
            })
        };
        let late_salary = match plan.next_salary.filter(|salary| salary.overdue) {
            None => None,
            Some(late) => {
                let salary = payments.iter().find(|payment| payment.source == ExpectedSource::Salary);
                let without = match salary {
                    None => None,
                    Some(salary) => {
                        let mut balances = Vec::with_capacity(days.len());
                        for day in &days {
                            let missing = if day.date >= next.start { salary.amount } else { Money::zero(currency) };
                            balances.push((day.date, day.expected.checked_sub(missing)?));
                        }
                        lowest(balances.into_iter())
                    }
                };
                Some(LateSalary { expected: late.expected, assumed: next.start, without })
            }
        };
        let per_day = match &everyday {
            Some(_) if accounts.has_checking && late_salary.is_none() => {
                Some(money(spendable_per_day(balance_now, &on_day, today, days_until(current_end)), currency)?)
            }
            _ => None,
        };
        let lists = self.planned.lists.iter().filter(|list| accounts.spendable[list.account as usize]);
        Ok(Outlook {
            periods: [period(start, current_end)?, period(next.start, next.end)?],
            start_of_next: low_point(next.start, next.end.min(next.start.add_days(START_DAYS - 1))),
            everyday_from: everyday.as_ref().map(|everyday| everyday.periods),
            per_day,
            late_salary,
            lists: lists
                .map(|list| BankList {
                    account: self.accounts[list.account as usize],
                    kind: list.kind,
                    at: list.at,
                    complete: list.complete,
                    outdated: list.outdated,
                })
                .collect(),
            list_missing: self.planned.list_missing.iter().any(|&account| accounts.spendable[account as usize]),
            later_bills: accounts
                .cards
                .iter()
                .filter_map(|card| {
                    let (bought_after, debit) = card.later?;
                    Some(LaterBill { card: card.name.clone(), bought_after, debit })
                })
                .collect(),
            balance_now: money(balance_now, currency)?,
            actual: self.actual_balances(accounts, start, balance_now)?,
            ahead: self.ahead_payments(accounts, next.end),
            payments,
            days,
        })
    }

    /// The accounts of `scope` money is spent from; of one kept twice the
    /// copy its bank was asked for last (see [`Database::original_of`]); over
    /// the periods of `plan`, or else those of `scope`.
    ///
    /// [`Database::original_of`]: crate::Database::original_of
    fn outlook_accounts<'a>(&'a self, scope: ReportScope, plan: Option<&'a ScopePlan>) -> Option<Accounts<'a>> {
        let mut accounts = self.forecast_accounts(scope)?;
        accounts.filter.plan = plan.unwrap_or(accounts.filter.plan);
        let kept = |bank: u32, accounts: &Accounts| {
            (0..self.accounts.len())
                .filter(|&index| accounts.spendable[index] && self.bank_accounts[index] == bank)
                .max_by_key(|&index| (self.last_read[index], self.bank_accounts[index] as usize == index))
        };
        let kept: Vec<Option<usize>> =
            (0..self.accounts.len()).map(|index| kept(self.bank_accounts[index], &accounts)).collect();
        for (index, kept) in kept.into_iter().enumerate() {
            accounts.spendable[index] &= kept == Some(index);
            // A transfer to it names the original, whichever copy counts.
            accounts.among[index] = kept.is_some();
        }
        self.foresee_card_bills(&mut accounts);
        Some(accounts)
    }

    /// Every payment to come of the accounts up to the end of `next`, each
    /// from the first source that knows it.
    fn expected_payments(&self, accounts: &Accounts, next: &Period) -> Result<Vec<ExpectedPayment>, MoneyError> {
        let zero = Money::zero(accounts.currency);
        let mut payments = Vec::new();
        // A booked one is in the balance already.
        for row in self.ahead_rows(accounts).filter(|row| row.pending && row.booked <= next.end) {
            payments.push(ExpectedPayment {
                date: row.booked,
                amount: Money::from_minor(row.amount, row.currency),
                name: self.ahead.get(&row.transaction).cloned().unwrap_or_default(),
                account: self.accounts[row.account as usize],
                source: ExpectedSource::Entry { transaction: row.transaction },
                certainty: Certainty::Expected,
                balance_after: zero,
            });
        }
        for planned in &self.planned.payments {
            if planned.date > next.end
                || !self.counts(planned.account, planned.currency, accounts)
                || self.internal(planned.counterpart, accounts)
            {
                continue;
            }
            payments.push(ExpectedPayment {
                date: planned.date,
                amount: Money::from_minor(planned.amount, planned.currency),
                name: planned.name.clone(),
                account: self.accounts[planned.account as usize],
                source: match planned.source {
                    PlannedSource::ScheduledTransfer => ExpectedSource::ScheduledTransfer,
                    PlannedSource::StandingOrder { period, cycle } => ExpectedSource::StandingOrder { period, cycle },
                    PlannedSource::Order(id) => ExpectedSource::Order(id),
                },
                certainty: planned.certainty,
                balance_after: zero,
            });
        }
        for (index, date, amount) in self.series_due(accounts, next.end)? {
            // The copy that counts of the account the series is on.
            let bank = self.bank_accounts[self.recurring[index].account as usize];
            let counted = (0..)
                .zip(&self.bank_accounts)
                .find(|&(account, of)| *of == bank && accounts.spendable[account as usize]);
            if counted.is_some_and(|(account, _)| self.planned.replaces(account, index, date)) {
                continue;
            }
            let series = &self.recurring[index].series;
            payments.push(ExpectedPayment {
                date,
                amount,
                name: series.name.clone(),
                account: series.account,
                source: ExpectedSource::Recurring { key: series.key.clone(), cadence: series.cadence },
                certainty: Certainty::Expected,
                balance_after: zero,
            });
        }
        for card in &accounts.cards {
            for bill in &card.bills {
                payments.push(ExpectedPayment {
                    date: bill.debit,
                    amount: money(-bill.amount(), accounts.currency)?,
                    name: card.name.clone(),
                    account: self.accounts[card.payer as usize],
                    source: ExpectedSource::CardBill {
                        card: self.accounts[card.card as usize],
                        statement: bill.statement,
                        so_far: money(bill.so_far, accounts.currency)?,
                        until_then: money(bill.until_then, accounts.currency)?,
                    },
                    certainty: Certainty::Expected,
                    balance_after: zero,
                });
            }
        }
        payments.extend(self.next_salary_payment(accounts, next.start));
        Ok(payments)
    }

    /// The salary that starts the next period on `date`: of the amount its
    /// series expects, else of the latest six's median. `None` outside salary
    /// periods, or if it is paid to none of the accounts.
    fn next_salary_payment(&self, accounts: &Accounts, date: Date) -> Option<ExpectedPayment> {
        accounts.filter.plan.next_salary?;
        let anchor = self.salary.anchor.as_ref()?;
        let candidate = self.salary.candidates.get(anchor.candidate)?;
        let latest = anchor.payments.last()?.transaction;
        let row = self.rows.iter().rev().find(|row| row.transaction == latest)?;
        let series = self.series_of.get(&latest).map(|&index| &self.recurring[index as usize].series);
        let series = series.filter(|series| series.is_reliable() && series.key.direction == Direction::In);
        let amount = series.map_or(candidate.typical_amount, |series| series.expected_amount);
        self.counts_at_bank(row.account, amount.currency(), accounts).then(|| ExpectedPayment {
            date,
            amount,
            name: candidate.name.clone(),
            account: self.accounts[row.account as usize],
            source: ExpectedSource::Salary,
            certainty: Certainty::Expected,
            balance_after: Money::zero(accounts.currency),
        })
    }
}

/// The lowest of `balances`, by date.
fn lowest(balances: impl Iterator<Item = (Date, Money)>) -> Option<LowPoint> {
    let mut lowest: Option<LowPoint> = None;
    let mut below_zero_from = None;
    for (date, balance) in balances {
        if balance.is_negative() && below_zero_from.is_none() {
            below_zero_from = Some(date);
        }
        if lowest.is_none_or(|lowest| balance.minor() < lowest.balance.minor()) {
            lowest = Some(LowPoint { date, balance, below_zero_from: None });
        }
    }
    lowest.map(|lowest| LowPoint { below_zero_from, ..lowest })
}

#[cfg(test)]
mod tests;
