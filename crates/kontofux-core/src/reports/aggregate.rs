/* aggregate.rs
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

// Report figures over an `Analysis` (design: docs/architecture.md, "Reports engine"):
// income, spending and what is left over per period and category.
//
// A query takes a scope (the sidebar's selection: all accounts, a group or
// an account), which decides the periods (its report cycle, see
// `reports::scope`), and counts only transactions on its accounts in its
// report currency (others are named as left out, never converted). Per
// transaction:
//
// - a transfer between two accounts in the scope is ignored (with all
//   accounts, every transfer between accounts in Kontofux cancels out);
//   one to or from an account outside the scope (or outside Kontofux) is
//   money moved: to or from savings and investments (a savings or
//   investment account, or an account outside Kontofux kept for savings)
//   or to or from "your other accounts";
// - else its category's role decides, by direction: money in of an income
//   category is income; money in of a spending category is a refund;
//   money in or out of a saving category is money moved from or to
//   savings; money out of any other category is spending; excluded
//   categories are ignored; without a category, money in is income and
//   money out spending.
//
// Income is all money in and spending all money out (both never below
// zero), so what is left over is the balance change of the scope's
// accounts (but for excluded categories and other currencies). The lines
// say what it was: purchases by category, money moved to savings and to
// other accounts; income by category, refunds, money moved from savings
// and from other accounts. The savings rate looks only at real income and
// real spending: refunds lower the spending they belong to, and moving
// money between own accounts is neither.
//
// Pending transactions count. Sums are `i128` and turn back into `Money`
// with an error instead of overflowing.

use std::collections::{BTreeSet, HashMap};

use super::analysis::{Analysis, Counterpart, Row, ScopePlan, NONE};
use super::model::{CategoryRole, Direction};
use super::periods::Period;
use super::scope::ReportScope;
use super::stats::{div_round, median};
use super::transfers::TransferCounterpart;
use crate::{Currency, Date, Money, MoneyError};

/// How many previous periods averages and the pace look at.
pub(super) const HISTORY_PERIODS: usize = 6;
/// Fewest previous periods for an average or a pace.
pub(super) const MIN_HISTORY_PERIODS: usize = 2;

/// The figures of one period in one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodReport {
    /// Index into the scope's periods (`Analysis::periods`).
    pub period_index: usize,
    pub period: Period,
    /// It holds today (it is the last one).
    pub is_current: bool,
    /// The report currency; every amount is in it.
    pub currency: Currency,
    /// All money in: income, refunds, money moved from savings and from
    /// the user's accounts outside the scope.
    pub income: Money,
    /// All money out, as a positive amount: purchases, money moved to
    /// savings and to the user's accounts outside the scope.
    pub spending: Money,
    /// `income - spending`: for one account, how its balance changed.
    pub left_over: Money,
    /// Of `income`: money back in spending categories.
    pub refunds: Money,
    /// Of `income`: moved from savings and the user's accounts outside the
    /// scope.
    pub moved_in: Money,
    /// Of `spending`: moved to savings and the user's accounts outside the
    /// scope.
    pub moved_out: Money,
    /// Real income minus real spending (refunds lowering spending, moves
    /// between own accounts left out): `left_over + moved_out - moved_in`.
    /// Negative when more was spent than earned.
    pub saved: Money,
    /// `saved` of real income (`income - refunds - moved_in`) in
    /// thousandths, rounded; `None` unless real income is above zero.
    pub savings_rate_permille: Option<i32>,
    /// The average of the previous complete periods, with at least two.
    pub average: Option<Averages>,
    /// Money out by line, the largest first: purchases per top-level
    /// category (children inside), without a category, moved to savings,
    /// moved to other accounts. They add up to `spending`.
    pub spending_by_category: Vec<CategoryLine>,
    /// Money in by line, like `spending_by_category`: income per category,
    /// refunds, without a category, moved from savings and from other
    /// accounts. They add up to `income`.
    pub income_by_category: Vec<CategoryLine>,
    /// Transactions counted as income or spending without a category.
    pub uncategorised_count: usize,
    /// Transactions counted in any figure.
    pub transaction_count: usize,
    /// Of `transaction_count`, those not booked yet.
    pub pending_count: usize,
    /// For the current period: purchases so far against the usual.
    pub pace: Option<Pace>,
    /// Currencies of transactions in the scope and period left out.
    pub excluded_currencies: Vec<Currency>,
}

/// Averages of previous complete periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Averages {
    /// How many periods (2 to 6).
    pub periods: usize,
    pub income: Money,
    pub spending: Money,
    pub left_over: Money,
}

/// What one line of a period's money in or out is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// A category (a top-level one with its children inside, or one of
    /// them as a child line).
    Category(u64),
    /// Without a category.
    Uncategorised,
    /// Money in only: money back in spending categories, with a child line
    /// per category.
    Refunds,
    /// Moved to (money out) or from (money in) savings and investments:
    /// saving categories and savings accounts outside the scope, with a
    /// child line per category and account.
    Savings,
    /// Moved to or from the user's other accounts outside the scope, with a
    /// child line per account.
    OtherAccounts,
    /// A child line of `Savings` or `OtherAccounts`: one account.
    Account(TransferCounterpart),
}

/// One line of a period's money in or out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryLine {
    pub kind: LineKind,
    /// The money in (in an income list) or out (in a spending list), never
    /// negative; includes the children's.
    pub amount: Money,
    /// Of the list's total, in thousandths; `None` if that isn't positive.
    pub share_permille: Option<i32>,
    /// Over the previous complete periods (with at least two).
    pub average: Option<Money>,
    /// Its transactions in the period (incl. the children's).
    pub count: usize,
    /// The lines inside it with transactions, the largest first.
    pub children: Vec<CategoryLine>,
}

/// How purchases in the current period compare with earlier periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// Purchases (spending without money moved to own accounts) in the
    /// current period so far.
    pub spent_so_far: Money,
    /// The median, over the previous complete periods, of what was spent
    /// on purchases by the same day of the period.
    pub typical_by_this_day: Money,
}

/// One period's totals in a trend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrendPoint {
    pub period_index: usize,
    pub income: Money,
    pub spending: Money,
    pub left_over: Money,
    /// Income without refunds and money moved from own accounts (see
    /// `PeriodReport::savings_rate_permille`).
    pub real_income: Money,
    /// Real income less real spending (`PeriodReport::saved`).
    pub saved: Money,
    pub savings_rate_permille: Option<i32>,
}

/// Which transactions of a period a drill-down shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// Counted under this category or one of its children; with a
    /// direction only its money in or out.
    Category { id: u64, direction: Option<Direction> },
    /// Counted as income (`In`) or spending (`Out`) without a category.
    Uncategorised(Direction),
    /// All money in.
    Income,
    /// All money out.
    Spending,
    /// Money back in spending categories.
    Refunds,
    /// Moved to (`Out`) or from (`In`) savings and investments.
    Savings(Direction),
    /// Moved to or from the user's other accounts outside the scope.
    OtherAccounts(Direction),
    /// Moved to or from this one of the user's accounts outside the scope.
    Account { account: TransferCounterpart, direction: Direction },
}

/// One period's amount of a category in a category trend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryTrendPoint {
    pub period_index: usize,
    /// Net and never below zero, as budgets count: money in less money out
    /// for an income category, money out less money in otherwise (refunds
    /// lower spending); includes the children's.
    pub amount: Money,
    /// The category's own budget for the period (without what carried
    /// over), if it has one in the report currency.
    pub budget: Option<Money>,
}

/// What one row counts as in a scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    Ignored,
    /// Counted by its category (an index, or [`NONE`]); the amount's sign
    /// says which way.
    Category(u32),
    /// Moved to or from one of the user's accounts outside the scope.
    Moved(Counterpart),
}

/// Where a row's money goes within its direction's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    /// A category's own amount (a top-level category or a child).
    Category(u32),
    Uncategorised,
    Account(Counterpart),
}

/// A top-level line of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Line {
    Category(u32),
    Uncategorised,
    Refunds,
    Savings,
    OtherAccounts,
}

/// A child line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Child {
    Category(u32),
    Account(Counterpart),
}

/// Amounts (magnitudes) and counts per slot of one direction.
type SlotSums = HashMap<Slot, (i128, usize)>;

/// Sums over some rows of one scope and currency, in minor units.
#[derive(Debug, Default)]
struct Sums {
    /// Money in, by slot.
    incoming: SlotSums,
    /// Money out (as magnitudes), by slot.
    outgoing: SlotSums,
    income: i128,
    spending: i128,
    refunds: i128,
    moved_in: i128,
    moved_out: i128,
    count: usize,
    pending: usize,
    other_currencies: BTreeSet<Currency>,
}

impl Sums {
    fn real_income(&self) -> i128 {
        self.income - self.refunds - self.moved_in
    }

    /// Real income less real spending.
    fn saved(&self) -> i128 {
        self.income - self.spending + self.moved_out - self.moved_in
    }

    /// Spending without money moved to own accounts.
    fn purchases(&self) -> i128 {
        self.spending - self.moved_out
    }
}

/// One query's scope: which accounts, which currency and which periods
/// count.
pub(super) struct Filter<'a> {
    pub(super) mask: Vec<bool>,
    pub(super) currency: Currency,
    /// The earliest transaction of the scope's accounts (`today` without):
    /// periods starting before it aren't complete there.
    pub(super) earliest: Date,
    /// The periods of the scope's report cycle.
    pub(super) plan: &'a ScopePlan,
}

impl Filter<'_> {
    pub(super) fn periods(&self) -> &[Period] {
        &self.plan.periods
    }
}

impl Analysis {
    /// The figures of period `index` in `scope`; `None` for an index out
    /// of range.
    pub fn period_report(&self, scope: ReportScope, index: usize) -> Option<Result<PeriodReport, MoneyError>> {
        let filter = self.filter(scope);
        let period = *filter.periods().get(index)?;
        Some(self.build_report(&filter, index, period))
    }

    /// Income, spending, left over and savings rate of the newest `count`
    /// periods (all with `usize::MAX`), oldest first; one pass over their
    /// transactions.
    pub fn trend(&self, scope: ReportScope, count: usize) -> Result<Vec<TrendPoint>, MoneyError> {
        let filter = self.filter(scope);
        let periods = filter.periods();
        let first = periods.len().saturating_sub(count);
        let mut totals: Vec<Sums> = (first..periods.len()).map(|_| Sums::default()).collect();
        self.for_each_in_periods(periods, first, |offset, row| {
            if let Some(class) = self.classify(row, &filter) {
                self.add_totals(&mut totals[offset], row, class);
            }
        });
        totals
            .into_iter()
            .enumerate()
            .map(|(offset, sums)| {
                Ok(TrendPoint {
                    period_index: first + offset,
                    income: money(sums.income, filter.currency)?,
                    spending: money(sums.spending, filter.currency)?,
                    left_over: money(sums.income - sums.spending, filter.currency)?,
                    real_income: money(sums.real_income(), filter.currency)?,
                    saved: money(sums.saved(), filter.currency)?,
                    savings_rate_permille: savings_rate(sums.saved(), sums.real_income()),
                })
            })
            .collect()
    }

    /// The net amount of `category` (with its children) in each of the
    /// newest `count` periods, oldest first, with its budget; amounts are
    /// money in less money out for an income category, money out less
    /// money in otherwise, never below zero (as budgets count). Empty for
    /// an unknown category.
    pub fn category_trend(
        &self,
        scope: ReportScope,
        category: u64,
        count: usize,
    ) -> Result<Vec<CategoryTrendPoint>, MoneyError> {
        let Some(&wanted) = self.category_index.get(&category) else {
            return Ok(Vec::new());
        };
        let filter = self.filter(scope);
        let periods = filter.periods();
        let first = periods.len().saturating_sub(count);
        let mut totals = vec![0i128; periods.len() - first];
        let income = self.node(wanted).role == CategoryRole::Income;
        self.for_each_in_periods(periods, first, |offset, row| {
            if self.counts_towards(self.classify(row, &filter), wanted) {
                let amount = i128::from(row.amount);
                totals[offset] += if income { amount } else { -amount };
            }
        });
        // A paused budget (see `budgets`) draws no line.
        let budget = self
            .budgets
            .iter()
            .find(|budget| budget.category_id == category)
            .filter(|budget| self.budget_category(budget).is_some());
        totals
            .into_iter()
            .enumerate()
            .map(|(offset, total)| {
                let period = &periods[first + offset];
                Ok(CategoryTrendPoint {
                    period_index: first + offset,
                    amount: money(total.max(0), filter.currency)?,
                    budget: budget.and_then(|budget| super::budgets::limit_for(budget, period, filter.currency)),
                })
            })
            .collect()
    }

    /// The ids of the transactions of period `index` in `scope` that
    /// `selection` picks, by date; empty for an index out of range.
    pub fn drill_down(&self, scope: ReportScope, index: usize, selection: Selection) -> Vec<u64> {
        let filter = self.filter(scope);
        let Some(period) = filter.periods().get(index) else {
            return Vec::new();
        };
        let wanted = match selection {
            Selection::Category { id, .. } => match self.category_index.get(&id) {
                Some(&index) => Some(index),
                None => return Vec::new(),
            },
            _ => None,
        };
        self.rows_between(period.start, period.end)
            .iter()
            .filter(|row| {
                let Some(class) = self.classify(row, &filter) else { return false };
                if class == Class::Ignored {
                    return false;
                }
                let direction = if row.amount > 0 { Direction::In } else { Direction::Out };
                let role = |c: u32| (c != NONE).then(|| self.node(c).role);
                match selection {
                    Selection::Category { direction: wanted_direction, .. } => {
                        wanted.is_some_and(|wanted| self.counts_towards(Some(class), wanted))
                            && wanted_direction.is_none_or(|d| d == direction)
                    }
                    Selection::Uncategorised(d) => class == Class::Category(NONE) && d == direction,
                    Selection::Income => direction == Direction::In,
                    Selection::Spending => direction == Direction::Out,
                    Selection::Refunds => {
                        direction == Direction::In
                            && matches!(class, Class::Category(c) if role(c) == Some(CategoryRole::Spending))
                    }
                    Selection::Savings(d) => {
                        d == direction
                            && match class {
                                Class::Category(c) => role(c) == Some(CategoryRole::Saving),
                                Class::Moved(counterpart) => self.is_savings(counterpart),
                                Class::Ignored => false,
                            }
                    }
                    Selection::OtherAccounts(d) => {
                        d == direction && matches!(class, Class::Moved(c) if !self.is_savings(c))
                    }
                    Selection::Account { account, direction: d } => {
                        d == direction && matches!(class, Class::Moved(c) if self.public_counterpart(c) == account)
                    }
                }
            })
            .map(|row| row.transaction)
            .collect()
    }

    pub(super) fn filter(&self, scope: ReportScope) -> Filter<'_> {
        let mask = self.scope_mask(scope);
        let earliest = self
            .account_earliest
            .iter()
            .zip(&mask)
            .filter_map(|(earliest, &included)| earliest.filter(|_| included))
            .min()
            .unwrap_or(self.today);
        Filter { currency: self.report_currency(scope), mask, earliest, plan: self.plan(scope) }
    }

    /// What `row` counts as; `None` outside the scope or currency.
    pub(super) fn classify(&self, row: &Row, filter: &Filter) -> Option<Class> {
        if !filter.mask[row.account as usize] || row.currency != filter.currency {
            return None;
        }
        if row.amount == 0 {
            return Some(Class::Ignored);
        }
        let in_scope = |counterpart: Counterpart| match counterpart {
            Counterpart::Account(index) => filter.mask[index as usize],
            _ => false,
        };
        Some(match row.counterpart {
            Counterpart::None if row.category == NONE => Class::Category(NONE),
            Counterpart::None => match self.node(row.category).role {
                CategoryRole::Excluded => Class::Ignored,
                _ => Class::Category(row.category),
            },
            counterpart if in_scope(counterpart) => Class::Ignored,
            counterpart => Class::Moved(counterpart),
        })
    }

    /// Whether a row of class `class` counts towards category `wanted`
    /// (it or one of its children).
    pub(super) fn counts_towards(&self, class: Option<Class>, wanted: u32) -> bool {
        match class {
            Some(Class::Category(c)) if c != NONE => c == wanted || self.node(c).parent == Some(wanted),
            _ => false,
        }
    }

    /// Calls `visit(offset, row)` for every row in `periods[first..]`,
    /// with `offset` the period's index minus `first`.
    fn for_each_in_periods(&self, periods: &[Period], first: usize, mut visit: impl FnMut(usize, &Row)) {
        let periods = &periods[first.min(periods.len())..];
        let (Some(start), Some(end)) = (periods.first(), periods.last()) else { return };
        let mut offset = 0;
        for row in self.rows_between(start.start, end.end) {
            while periods[offset].end < row.day {
                offset += 1;
            }
            visit(offset, row);
        }
    }

    /// Whether money of class `class` (not ignored) is moved to or from
    /// savings or own accounts, rather than income or spending of the
    /// user's.
    fn is_moved(&self, class: Class) -> bool {
        match class {
            Class::Moved(_) => true,
            Class::Category(c) => c != NONE && self.node(c).role == CategoryRole::Saving,
            Class::Ignored => false,
        }
    }

    /// Adds `row` of `class` to the totals of `sums` (not to its slots).
    fn add_totals(&self, sums: &mut Sums, row: &Row, class: Class) {
        if class == Class::Ignored {
            return;
        }
        let amount = i128::from(row.amount);
        let moved = self.is_moved(class);
        if amount > 0 {
            sums.income += amount;
            if moved {
                sums.moved_in += amount;
            } else if matches!(class, Class::Category(c) if c != NONE && self.node(c).role == CategoryRole::Spending) {
                sums.refunds += amount;
            }
        } else {
            sums.spending -= amount;
            if moved {
                sums.moved_out -= amount;
            }
        }
        sums.count += 1;
        sums.pending += usize::from(row.pending);
    }

    fn sums(&self, filter: &Filter, start: Date, end: Date) -> Sums {
        let mut sums = Sums::default();
        for row in self.rows_between(start, end) {
            if !filter.mask[row.account as usize] {
                continue;
            }
            let Some(class) = self.classify(row, filter) else {
                sums.other_currencies.insert(row.currency);
                continue;
            };
            let slot = match class {
                Class::Ignored => continue,
                Class::Category(NONE) => Slot::Uncategorised,
                Class::Category(c) => Slot::Category(c),
                Class::Moved(counterpart) => Slot::Account(counterpart),
            };
            self.add_totals(&mut sums, row, class);
            let amount = i128::from(row.amount);
            let entry = if amount > 0 { sums.incoming.entry(slot) } else { sums.outgoing.entry(slot) }.or_default();
            entry.0 += amount.abs();
            entry.1 += 1;
        }
        sums
    }

    fn build_report(&self, filter: &Filter, index: usize, period: Period) -> Result<PeriodReport, MoneyError> {
        let currency = filter.currency;
        let sums = self.sums(filter, period.start, period.end);
        let history: Vec<Sums> = self
            .history_periods(filter, index)
            .iter()
            .map(|previous| self.sums(filter, previous.start, previous.end))
            .collect();
        let has_history = history.len() >= MIN_HISTORY_PERIODS;
        let periods = history.len() as i128;
        let average = |value: &dyn Fn(&Sums) -> i128| -> Result<Option<Money>, MoneyError> {
            if !has_history {
                return Ok(None);
            }
            let total: i128 = history.iter().map(value).sum();
            money(div_round(total, periods), currency).map(Some)
        };

        let average_totals = match (
            average(&|s: &Sums| s.income)?,
            average(&|s: &Sums| s.spending)?,
            average(&|s: &Sums| s.income - s.spending)?,
        ) {
            (Some(income), Some(spending), Some(left_over)) => {
                Some(Averages { periods: history.len(), income, spending, left_over })
            }
            _ => None,
        };
        let is_current = index + 1 == filter.periods().len();
        let pace = if is_current && has_history { self.pace(filter, &period, index, sums.purchases())? } else { None };
        let uncategorised_count = [&sums.incoming, &sums.outgoing]
            .iter()
            .filter_map(|slots| slots.get(&Slot::Uncategorised))
            .map(|&(_, count)| count)
            .sum();

        Ok(PeriodReport {
            period_index: index,
            period,
            is_current,
            currency,
            income: money(sums.income, currency)?,
            spending: money(sums.spending, currency)?,
            left_over: money(sums.income - sums.spending, currency)?,
            refunds: money(sums.refunds, currency)?,
            moved_in: money(sums.moved_in, currency)?,
            moved_out: money(sums.moved_out, currency)?,
            saved: money(sums.saved(), currency)?,
            savings_rate_permille: savings_rate(sums.saved(), sums.real_income()),
            average: average_totals,
            spending_by_category: self.lines(&sums, &history, Direction::Out, currency)?,
            income_by_category: self.lines(&sums, &history, Direction::In, currency)?,
            uncategorised_count,
            transaction_count: sums.count,
            pending_count: sums.pending,
            pace,
            excluded_currencies: sums.other_currencies.into_iter().collect(),
        })
    }

    /// Up to [`HISTORY_PERIODS`] complete periods of the filter's scope
    /// before period `index`; a period starting before the earliest
    /// transaction of the scope (`Filter::earliest`) isn't complete: an
    /// account whose bank gave a shorter history has no near-empty periods
    /// in its averages.
    pub(super) fn history_periods<'a>(&self, filter: &Filter<'a>, index: usize) -> &'a [Period] {
        let periods = &filter.plan.periods;
        let first_complete = periods.partition_point(|p| p.start < filter.earliest);
        let from = index.saturating_sub(HISTORY_PERIODS).max(first_complete);
        &periods[from.min(index)..index.min(periods.len())]
    }

    fn pace(&self, filter: &Filter, period: &Period, index: usize, spent: i128) -> Result<Option<Pace>, MoneyError> {
        let elapsed = period.start.days_until(self.today).max(0);
        let mut typical: Vec<i128> = self
            .history_periods(filter, index)
            .iter()
            .map(|previous| {
                self.sums(filter, previous.start, previous.start.add_days(elapsed).min(previous.end)).purchases()
            })
            .collect();
        let Some(typical) = median(&mut typical) else { return Ok(None) };
        Ok(Some(Pace {
            spent_so_far: money(spent, filter.currency)?,
            typical_by_this_day: money(typical, filter.currency)?,
        }))
    }

    /// Where `slot`'s money in `direction` shows: its top-level line and,
    /// if any, the child line within it.
    fn place(&self, slot: Slot, direction: Direction) -> (Line, Option<Child>) {
        match slot {
            Slot::Uncategorised => (Line::Uncategorised, None),
            Slot::Account(counterpart) => {
                let line = if self.is_savings(counterpart) { Line::Savings } else { Line::OtherAccounts };
                (line, Some(Child::Account(counterpart)))
            }
            Slot::Category(c) => {
                let node = self.node(c);
                let top = node.parent.unwrap_or(c);
                match (node.role, direction) {
                    (CategoryRole::Saving, _) => (Line::Savings, Some(Child::Category(top))),
                    (CategoryRole::Spending, Direction::In) => (Line::Refunds, Some(Child::Category(top))),
                    _ => (Line::Category(top), node.parent.map(|_| Child::Category(c))),
                }
            }
        }
    }

    /// `sums`'s lines in `direction` with their totals and counts, and
    /// their children's.
    fn line_totals(&self, sums: &Sums, direction: Direction) -> HashMap<Line, LineTotals> {
        let slots = match direction {
            Direction::In => &sums.incoming,
            Direction::Out => &sums.outgoing,
        };
        let mut lines: HashMap<Line, LineTotals> = HashMap::new();
        for (&slot, &(amount, count)) in slots {
            let (line, child) = self.place(slot, direction);
            let entry = lines.entry(line).or_default();
            entry.total.0 += amount;
            entry.total.1 += count;
            if let Some(child) = child {
                let child = entry.children.entry(child).or_default();
                child.0 += amount;
                child.1 += count;
            }
        }
        lines
    }

    /// The lines of money in or out (`direction`), with averages over
    /// `history`.
    fn lines(
        &self,
        sums: &Sums,
        history: &[Sums],
        direction: Direction,
        currency: Currency,
    ) -> Result<Vec<CategoryLine>, MoneyError> {
        let total = match direction {
            Direction::In => sums.income,
            Direction::Out => sums.spending,
        };
        let has_history = history.len() >= MIN_HISTORY_PERIODS;
        let history_totals: Vec<HashMap<Line, LineTotals>> =
            history.iter().map(|s| self.line_totals(s, direction)).collect();
        let average = |amount_of: &dyn Fn(&HashMap<Line, LineTotals>) -> i128| -> Result<Option<Money>, MoneyError> {
            if !has_history {
                return Ok(None);
            }
            let sum: i128 = history_totals.iter().map(amount_of).sum();
            money(div_round(sum, history.len() as i128), currency).map(Some)
        };
        let mut lines = Vec::new();
        for (line, LineTotals { total: (amount, count), children }) in self.line_totals(sums, direction) {
            let mut child_lines = Vec::with_capacity(children.len());
            for (child, (child_amount, child_count)) in children {
                child_lines.push(CategoryLine {
                    kind: self.child_kind(child),
                    amount: money(child_amount, currency)?,
                    share_permille: None,
                    average: average(&|totals| {
                        totals.get(&line).and_then(|t| t.children.get(&child)).map_or(0, |&(amount, _)| amount)
                    })?,
                    count: child_count,
                    children: Vec::new(),
                });
            }
            sort_lines(&mut child_lines);
            lines.push(CategoryLine {
                kind: self.line_kind(line),
                amount: money(amount, currency)?,
                share_permille: share(amount, total),
                average: average(&|totals| totals.get(&line).map_or(0, |t| t.total.0))?,
                count,
                children: child_lines,
            });
        }
        sort_lines(&mut lines);
        Ok(lines)
    }

    fn line_kind(&self, line: Line) -> LineKind {
        match line {
            Line::Category(c) => LineKind::Category(self.node(c).id),
            Line::Uncategorised => LineKind::Uncategorised,
            Line::Refunds => LineKind::Refunds,
            Line::Savings => LineKind::Savings,
            Line::OtherAccounts => LineKind::OtherAccounts,
        }
    }

    fn child_kind(&self, child: Child) -> LineKind {
        match child {
            Child::Category(c) => LineKind::Category(self.node(c).id),
            Child::Account(counterpart) => LineKind::Account(self.public_counterpart(counterpart)),
        }
    }
}

/// A line's amount and count (including its children's), and its
/// children's.
#[derive(Debug, Default)]
struct LineTotals {
    total: (i128, usize),
    children: HashMap<Child, (i128, usize)>,
}

/// The largest amount first; ties in a fixed order of kinds (categories
/// by id, without a category last).
fn sort_lines(lines: &mut [CategoryLine]) {
    lines.sort_by_key(|line| (std::cmp::Reverse(line.amount.minor()), kind_order(line.kind)));
}

fn kind_order(kind: LineKind) -> (u8, u64) {
    match kind {
        LineKind::Category(id) => (0, id),
        LineKind::Refunds => (1, 0),
        LineKind::Savings => (2, 0),
        LineKind::OtherAccounts => (3, 0),
        LineKind::Account(TransferCounterpart::Account(id)) => (4, id),
        LineKind::Account(TransferCounterpart::OtherAccount(id)) => (5, id),
        LineKind::Account(TransferCounterpart::Unknown) => (6, 0),
        LineKind::Uncategorised => (7, 0),
    }
}

pub(super) fn money(minor: i128, currency: Currency) -> Result<Money, MoneyError> {
    Money::from_minor_i128(minor, currency)
}

/// `saved / real_income` in thousandths, if real income is positive.
fn savings_rate(saved: i128, real_income: i128) -> Option<i32> {
    (real_income > 0)
        .then(|| div_round(saved * 1000, real_income).clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32)
}

/// `amount / total` in thousandths, if `total` is positive.
fn share(amount: i128, total: i128) -> Option<i32> {
    (total > 0).then(|| div_round(amount * 1000, total).clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32)
}

#[cfg(test)]
mod tests;
