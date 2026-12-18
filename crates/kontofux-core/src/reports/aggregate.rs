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
//   or to or from "your other accounts"; a purchase or sale of securities
//   is such a transfer between the cash account and the securities account:
//   by the entry it is linked to, else by its text. Then it stays in the
//   scope only if every securities account it may be with is in it (see
//   `SecuritiesTrades::depots_of`), else it is moved to or from savings;
// - else its category's role decides: income categories add up to income,
//   both directions (a salary taken back is no spending), spending
//   categories to spending, both directions (a refund lowers it); money in
//   or out of a saving category is moved from or to savings; without a
//   category, money in is income and money out spending;
// - a transfer to or from an account in the scope from before Kontofux knows
//   that account's transactions (its bank gave a shorter history) is moved,
//   or spending for a credit card, whose purchases are missing then; one to
//   an account in another currency is moved too;
// - a card bill (the built-in "Credit Card Statement" category) without its
//   booking on the card: for a card whose bank gives only purchases (it
//   books no payments at all) it is ignored where that card is in the scope
//   and moved to it elsewhere; else it may be for another card, so it is
//   never ignored: moved to the card it names (by the scheme: Visa,
//   Mastercard, …, if that leaves one) or to an unknown account. Spending
//   where Kontofux knows no card's purchases then (a card not in Kontofux,
//   or from before its history); other excluded categories are
//   neither income nor spending, so their money is listed with the money
//   moved to other accounts;
// - an entry the bank dates after the current period's end isn't counted
//   yet (the forecast lists it);
// - a trade of a securities account in the scope paid by an account outside
//   it is money moved in (a sale's proceeds moved out), as
//   `Analysis::depot_flows` (`reports::change`) finds them; where a trade's
//   payment can't be placed, `PeriodReport::moved_gap` says so. The Overview
//   splits a period's change with the same figures.
//
// Income, spending and the money moved always add up to `left_over`: the
// balance change of the scope's accounts and, if it has securities
// accounts, what was put into them (but for other currencies); their price
// changes are in no figure. Spending
// is never below zero: refunds are netted per top-level category, and where
// more came back than was spent in one (a tax refund), the rest is income
// ("refunds").
//
// What is usual is described in `reports::usual`, single categories are
// compared with their plain average (most have periods without any, so a
// median says nothing). Both look only at complete periods (`is_complete`).
//
// Pending transactions count. Sums are `i128` and turn back into `Money`
// with an error instead of overflowing.

use std::collections::{BTreeSet, HashMap};

use super::analysis::{AccountInfo, Analysis, Counterpart, Row, ScopePlan, NONE};
use super::model::{CategoryRole, Direction};
use super::periods::Period;
use super::recurring::SeriesStatus;
use super::scope::ReportScope;
use super::stats::div_round;
use super::transfers::TransferCounterpart;
use super::usual::{typical, MAX_USUAL_PERIODS, MIN_USUAL_PERIODS, SEASON_PERIODS};
use crate::{AccountType, Currency, Date, Money, MoneyError};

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
    /// Money earned: without money moved between the user's accounts.
    /// Below zero only if more was taken back than came in.
    pub income: Money,
    /// Money spent, as a positive amount: net of refunds per top-level
    /// category and without money moved between the user's accounts. Never
    /// below zero: what came back beyond what was spent in a category is
    /// income.
    pub spending: Money,
    /// Moved from savings and the user's accounts outside the scope, also
    /// what the scope's securities accounts got from outside it (a purchase
    /// paid by an account outside, see `Analysis::depot_flows`).
    pub moved_in: Money,
    /// Moved to savings and the user's accounts outside the scope (also a
    /// sale's proceeds paid to an account outside).
    pub moved_out: Money,
    /// Why the money moved may be incomplete: a trade of the scope's
    /// securities accounts whose payment can't be placed.
    pub moved_gap: Option<super::change::Gap>,
    /// How the balance of the scope's accounts changed, with what was put
    /// into its securities accounts but without their price changes:
    /// `income - spending + moved_in - moved_out`.
    pub left_over: Money,
    /// Money back in spending categories, which `spending` is net of.
    pub refunds: Money,
    /// Of `left_over`: what was put into the scope's securities accounts
    /// (purchases less sales paid from or to its accounts, or from outside
    /// it); it is on no cash account of the scope.
    pub invested: Money,
    /// The scope holds a securities account, so `left_over` includes what
    /// was put into it.
    pub with_depots: bool,
    /// `income - spending`: negative when more was spent than earned.
    pub saved: Money,
    /// `saved` of `income` in thousandths, rounded; `None` unless income is
    /// above zero.
    pub savings_rate_permille: Option<i32>,
    /// What is usual, from the complete periods before this one; `None`
    /// with fewer than [`MIN_USUAL_PERIODS`].
    pub usual: Option<Usual>,
    /// How many complete periods there are before this one (at most
    /// [`MAX_USUAL_PERIODS`] are counted).
    pub complete_before: usize,
    /// Spending by line, the largest first: per top-level category
    /// (children inside) and without a category. They add up to
    /// `spending`.
    pub spending_by_category: Vec<CategoryLine>,
    /// Income by line, like `spending_by_category`. They add up to
    /// `income`.
    pub income_by_category: Vec<CategoryLine>,
    /// Where `moved_in` came from: savings and other accounts.
    pub moved_in_by_account: Vec<CategoryLine>,
    /// Where `moved_out` went: savings and other accounts.
    pub moved_out_by_account: Vec<CategoryLine>,
    /// Transactions counted as income or spending without a category.
    pub uncategorised_count: usize,
    /// Transactions counted in any figure.
    pub transaction_count: usize,
    /// Of `transaction_count`, those not booked yet.
    pub pending_count: usize,
    /// For the current period: spending so far against the usual.
    pub pace: Option<Pace>,
    /// Currencies of transactions in the scope and period left out.
    pub excluded_currencies: Vec<Currency>,
    /// Every cash account in the scope is a credit card: its money comes in when
    /// its bill is paid, so spending more than it received is no warning.
    pub only_credit_cards: bool,
}

impl PeriodReport {
    /// By how much more was spent than received (above zero), if it was:
    /// also counting money moved in from the user's other accounts (an
    /// account fed by them is fine while it has money left), never for a
    /// credit card alone.
    pub fn overspent(&self) -> Option<Money> {
        if self.only_credit_cards || !self.saved.is_negative() || !self.left_over.is_negative() {
            return None;
        }
        // Money moved away isn't spent, money moved in was received.
        let closest = if self.saved.minor() > self.left_over.minor() { self.saved } else { self.left_over };
        closest.checked_neg().ok()
    }
}

/// What is usual in a scope (see `reports::usual`): income, spending and
/// the money moved each on its own, left over from them. Payments that come every two months or
/// less often count with their share of a month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usual {
    pub income: UsualAmount,
    pub spending: UsualAmount,
    /// `income - spending` and what is usually moved; from the most periods
    /// any of them is from.
    pub left_over: UsualAmount,
    /// What is usually moved in less moved out (a savings group's
    /// payments in).
    pub moved: UsualAmount,
}

impl Usual {
    /// What is usually saved of the usual income, in thousandths; `None`
    /// unless that is above zero.
    pub fn savings_rate_permille(&self) -> Option<i32> {
        let (income, spending) = (i128::from(self.income.amount.minor()), i128::from(self.spending.amount.minor()));
        savings_rate(income - spending, income)
    }
}

/// One usual amount and the periods it is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsualAmount {
    pub amount: Money,
    /// Of how many complete periods it is the median
    /// ([`MIN_USUAL_PERIODS`] to [`MAX_USUAL_PERIODS`]).
    pub periods: usize,
    /// These are the periods since a lasting change (a pay rise, a new
    /// rent), not all there are.
    pub since_change: bool,
}

/// The mean of a category over complete periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Average {
    pub amount: Money,
    /// How many periods ([`MIN_USUAL_PERIODS`] to [`MAX_USUAL_PERIODS`]).
    pub periods: usize,
}

/// What one line of a period's money in or out is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// A category (a top-level one with its children inside, or one of
    /// them as a child line).
    Category(u64),
    /// Without a category.
    Uncategorised,
    /// In the income list: what came back in spending categories beyond
    /// what was spent there in the period, with a child line per category.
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
    /// The money in (in a list of money in) or out (of money out), net;
    /// includes the children's. Below zero only for [`LineKind::Refunds`],
    /// a child with more refunded than spent, and income taken back.
    pub amount: Money,
    /// Of the list's total, in thousandths; `None` if that or the line
    /// isn't positive.
    pub share_permille: Option<i32>,
    /// Over the complete periods before (see [`Average`]); only for
    /// categories.
    pub average: Option<Average>,
    /// Its transactions in the period (incl. the children's).
    pub count: usize,
    /// The lines inside it with transactions, the largest first.
    pub children: Vec<CategoryLine>,
}

/// How spending in the current period compares with earlier periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// [`PeriodReport::spending`] so far.
    pub spent_so_far: Money,
    /// What was usually spent by the same day of the period (see
    /// `reports::usual`; yearly payments only count on the day they are
    /// made).
    pub typical_by_this_day: Money,
}

/// One period's totals in a trend, as [`PeriodReport`] has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrendPoint {
    pub period_index: usize,
    /// It is over and its figures are whole: what is usual is taken from
    /// such periods only.
    pub complete: bool,
    pub income: Money,
    pub spending: Money,
    pub left_over: Money,
    pub saved: Money,
    pub savings_rate_permille: Option<i32>,
    /// Moved in less moved out.
    pub moved: Money,
}

/// Which transactions of a period a drill-down shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// Counted under this category or one of its children; with a
    /// direction only its money in or out.
    Category { id: u64, direction: Option<Direction> },
    /// Counted as income (`In`) or spending (`Out`) without a category.
    Uncategorised(Direction),
    /// What [`PeriodReport::income`] is made of (refunds aside).
    Income,
    /// What [`PeriodReport::spending`] is made of, refunds included.
    Spending,
    /// Those of [`LineKind::Refunds`]: of the spending categories with more
    /// refunded than spent.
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
    /// As [`TrendPoint::complete`].
    pub complete: bool,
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
    /// Counted by its category (an index, or [`NONE`]); the role and the
    /// amount's sign say how.
    Category(u32),
    /// In a category the user counts as neither income nor spending.
    Excluded(u32),
    /// Moved to or from one of the user's accounts outside the scope.
    Moved(Counterpart),
}

/// What money of a class is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flow {
    Income,
    Spending,
    Moved,
}

/// A top-level line of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Line {
    Category(u32),
    Uncategorised,
    Savings,
    OtherAccounts,
}

/// A child line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Child {
    Category(u32),
    Account(Counterpart),
}

/// A line's amount and count (including its children's), and its
/// children's.
#[derive(Debug, Default)]
struct LineSum {
    total: (i128, usize),
    children: HashMap<Child, (i128, usize)>,
}

type Lines = HashMap<Line, LineSum>;

/// Totals over some rows of one scope and currency, in minor units.
#[derive(Debug, Default, Clone)]
struct Totals {
    /// Net money in of income.
    earned: i128,
    /// Net money out of spending, per top-level category ([`NONE`] for money
    /// out without a category): below zero for one with more refunded.
    spent: HashMap<u32, i128>,
    /// Money in of spending categories, which `spent` is net of.
    refunds: i128,
    moved_in: i128,
    moved_out: i128,
    count: usize,
    pending: usize,
}

impl Totals {
    /// What came back in a category beyond what was spent there counts as
    /// income (a tax refund).
    fn income(&self) -> i128 {
        self.earned + self.spent.values().map(|&net| (-net).max(0)).sum::<i128>()
    }

    fn spending(&self) -> i128 {
        self.spent.values().map(|&net| net.max(0)).sum()
    }

    fn saved(&self) -> i128 {
        self.income() - self.spending()
    }

    fn left_over(&self) -> i128 {
        self.saved() + self.moved_in - self.moved_out
    }
}

/// [`Totals`] with their lines.
#[derive(Debug, Default)]
struct Sums {
    totals: Totals,
    /// Net money in.
    income: Lines,
    /// Net money out.
    spending: Lines,
    moved_in: Lines,
    moved_out: Lines,
    other_currencies: BTreeSet<Currency>,
    /// See [`PeriodReport::moved_gap`].
    moved_gap: Option<super::change::Gap>,
}

/// What card bills in a scope need to know.
#[derive(Debug)]
struct CardBills {
    /// The user has a credit card account.
    any_card: bool,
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
    cards: CardBills,
    /// Per account index: from when Kontofux knows its transactions, the
    /// start of the period its first one is in (so a period holds a transfer
    /// to it and its side of it, or neither); `None` without any.
    history_from: Vec<Option<Date>>,
}

impl Filter<'_> {
    pub(super) fn periods(&self) -> &[Period] {
        &self.plan.periods
    }

    /// The last day of the current period.
    pub(super) fn end(&self) -> Date {
        self.periods().last().map_or(Date::MAX, |period| period.end)
    }

    /// The index of the first period with a transaction of the scope.
    fn first_period(&self) -> usize {
        let periods = self.periods();
        periods.partition_point(|period| period.end < self.earliest).min(periods.len().saturating_sub(1))
    }

    /// Whether the figures of period `index` are whole: it is over, it
    /// began after the scope's first transaction (an account whose bank
    /// gave a shorter history has no near-empty periods) and no checking
    /// account of the scope has a gap in its history there.
    fn is_complete(&self, index: usize) -> bool {
        let periods = self.periods();
        index + 1 < periods.len()
            && periods[index].start >= self.earliest
            && !self.plan.gaps.get(index).is_some_and(|gaps| gaps.iter().any(|&account| self.mask[account as usize]))
    }

    /// The latest complete periods before period `index`, at most
    /// [`MAX_USUAL_PERIODS`] and [`SEASON_PERIODS`] before them, the oldest
    /// first: what usual amounts (the latest twelve, the others to tell a
    /// season), averages, suggestions and the forecast (the latest twelve)
    /// look at.
    pub(super) fn complete_before(&self, index: usize) -> Vec<Period> {
        let mut periods: Vec<Period> = (self.first_period()..index.min(self.periods().len()))
            .rev()
            .filter(|&index| self.is_complete(index))
            .take(MAX_USUAL_PERIODS + SEASON_PERIODS)
            .map(|index| self.periods()[index])
            .collect();
        periods.reverse();
        periods
    }
}

/// The share per period of the payments that come every two months or less
/// often, by series (an index into `Analysis::recurring`): a period with
/// one isn't unusual, and one without still has to save up for it.
#[derive(Debug, Default)]
pub(super) struct RarePayments(HashMap<u32, (Class, Flow, i128)>);

impl RarePayments {
    pub(super) fn has(&self, row: &Row) -> bool {
        self.0.contains_key(&row.series)
    }

    /// Their shares, counted with `count` (signed, money in above zero).
    fn sum(&self, count: impl Fn(Flow, i128) -> i128) -> i128 {
        self.0.values().map(|&(_, flow, share)| count(flow, share)).sum()
    }

    /// Of those `counts` picks by class (signed, money in above zero).
    pub(super) fn sum_of(&self, counts: impl Fn(Class) -> bool) -> i128 {
        self.0.values().filter(|(class, ..)| counts(*class)).map(|&(.., share)| share).sum()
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

    /// What is usual in `scope` by now: from the complete periods before
    /// the current one. `None` with fewer than [`MIN_USUAL_PERIODS`].
    pub fn usual(&self, scope: ReportScope) -> Result<Option<Usual>, MoneyError> {
        let filter = self.filter(scope);
        let current = filter.periods().len().saturating_sub(1);
        self.usual_before(&filter, current, &filter.complete_before(current))
    }

    /// Income, spending, left over and savings rate of the newest `count`
    /// periods (all with `usize::MAX`) since the scope's first transaction,
    /// oldest first; one pass over their transactions.
    pub fn trend(&self, scope: ReportScope, count: usize) -> Result<Vec<TrendPoint>, MoneyError> {
        let filter = self.filter(scope);
        let periods = filter.periods();
        let first = periods.len().saturating_sub(count).max(filter.first_period());
        let mut totals = vec![Totals::default(); periods.len().saturating_sub(first)];
        if count == 0 {
            totals.clear();
        }
        self.for_each_in_periods(periods, first, |offset, row| {
            if let (Some(totals), Some(class)) = (totals.get_mut(offset), self.classify(row, &filter)) {
                self.add(totals, row, class);
            }
        });
        for (offset, totals) in totals.iter_mut().enumerate() {
            let period = periods[first + offset];
            for flow in self.depot_flows(&filter, period.start, period.end).flows {
                add_moved(totals, flow.amount);
            }
        }
        totals
            .into_iter()
            .enumerate()
            .map(|(offset, totals)| {
                Ok(TrendPoint {
                    period_index: first + offset,
                    complete: filter.is_complete(first + offset),
                    income: money(totals.income(), filter.currency)?,
                    spending: money(totals.spending(), filter.currency)?,
                    left_over: money(totals.left_over(), filter.currency)?,
                    saved: money(totals.saved(), filter.currency)?,
                    savings_rate_permille: savings_rate(totals.saved(), totals.income()),
                    moved: money(totals.moved_in - totals.moved_out, filter.currency)?,
                })
            })
            .collect()
    }

    /// The net amount of `category` (with its children) in each of the
    /// newest `count` periods since the scope's first transaction, oldest
    /// first, with its budget; amounts are money in less money out for an
    /// income category, money out less money in otherwise, never below zero
    /// (as budgets count). Empty for an unknown category.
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
        let first = periods.len().saturating_sub(count).max(filter.first_period());
        let mut totals = vec![0i128; periods.len().saturating_sub(first)];
        if count == 0 {
            totals.clear();
        }
        let income = self.node(wanted).role == CategoryRole::Income;
        self.for_each_in_periods(periods, first, |offset, row| {
            if let Some(total) = totals.get_mut(offset) {
                if self.counts_towards(self.classify(row, &filter), wanted) {
                    let amount = i128::from(row.amount);
                    *total += if income { amount } else { -amount };
                }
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
                    complete: filter.is_complete(first + offset),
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
        let refunded: Vec<Line> = match selection {
            Selection::Refunds => {
                let spending = self.sums(&filter, period.start, period.end).spending;
                spending.into_iter().filter(|(_, sum)| sum.total.0 < 0).map(|(line, _)| line).collect()
            }
            _ => Vec::new(),
        };
        self.rows_between(period.start, period.end)
            .iter()
            .filter(|row| {
                let Some(class) = self.classify(row, &filter) else { return false };
                let Some(flow) = self.flow(class, row) else { return false };
                let direction = if row.amount > 0 { Direction::In } else { Direction::Out };
                let line = || self.place(class, flow).map(|(line, _)| line);
                match selection {
                    Selection::Category { direction: wanted_direction, .. } => {
                        wanted.is_some_and(|wanted| self.counts_towards(Some(class), wanted))
                            && wanted_direction.is_none_or(|d| d == direction)
                    }
                    Selection::Uncategorised(d) => class == Class::Category(NONE) && d == direction,
                    Selection::Income => flow == Flow::Income,
                    Selection::Spending => flow == Flow::Spending,
                    Selection::Refunds => flow == Flow::Spending && line().is_some_and(|line| refunded.contains(&line)),
                    Selection::Savings(d) => d == direction && line() == Some(Line::Savings),
                    Selection::OtherAccounts(d) => d == direction && line() == Some(Line::OtherAccounts),
                    Selection::Account { account, direction: d } => {
                        d == direction && matches!(class, Class::Moved(c) if self.public_counterpart(c) == account)
                    }
                }
            })
            .map(|row| row.transaction)
            .chain(self.depot_flows(&filter, period.start, period.end).flows.into_iter().filter_map(|flow| {
                let direction = if flow.amount > 0 { Direction::In } else { Direction::Out };
                let line = self.place(Class::Moved(flow.counterpart), Flow::Moved).map(|(line, _)| line);
                let picked = match selection {
                    Selection::Savings(d) => d == direction && line == Some(Line::Savings),
                    Selection::OtherAccounts(d) => d == direction && line == Some(Line::OtherAccounts),
                    Selection::Account { account, direction: d } => {
                        d == direction && self.public_counterpart(flow.counterpart) == account
                    }
                    _ => false,
                };
                flow.transaction.filter(|_| picked)
            }))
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
        let plan = self.plan(scope);
        let cards = self.card_bills();
        let history_from = self
            .account_earliest
            .iter()
            .map(|earliest| {
                let earliest = (*earliest)?;
                let holds = plan.periods.partition_point(|period| period.end < earliest);
                Some(plan.periods.get(holds).map_or(earliest, |period| period.start.min(earliest)))
            })
            .collect();
        Filter { currency: self.report_currency(scope), mask, earliest, plan, cards, history_from }
    }

    fn card_bills(&self) -> CardBills {
        let card = |info: &Option<AccountInfo>| info.is_some_and(|info| info.account_type == AccountType::CreditCard);
        CardBills { any_card: self.account_info.iter().any(card) }
    }

    /// What `row` counts as; `None` outside the scope or currency.
    pub(super) fn classify(&self, row: &Row, filter: &Filter) -> Option<Class> {
        if !filter.mask[row.account as usize] || row.currency != filter.currency {
            return None;
        }
        if row.amount == 0 || row.booked > filter.end() {
            return Some(Class::Ignored);
        }
        let in_scope = |counterpart: Counterpart| match counterpart {
            Counterpart::Account(index) => filter.mask[index as usize],
            _ => false,
        };
        // A trade by its text: which securities account it is with may be
        // open, but not that it stays in the scope if all possible ones do.
        let stays = self
            .trade_depots
            .get(row.trade as usize)
            .is_some_and(|depots| !depots.is_empty() && depots.iter().all(|&depot| filter.mask[depot as usize]));
        Some(match row.counterpart {
            Counterpart::None if stays => Class::Ignored,
            Counterpart::None if row.category == NONE => Class::Category(NONE),
            Counterpart::None => match self.node(row.category).role {
                CategoryRole::Excluded => self.classify_excluded(row, filter),
                _ => Class::Category(row.category),
            },
            Counterpart::Account(other) if in_scope(row.counterpart) => self.classify_internal(row, other, filter),
            counterpart => Class::Moved(counterpart),
        })
    }

    /// What a transfer to or from `other`, an account in the scope, counts
    /// as: nothing, unless Kontofux doesn't know the other side then (its
    /// history starts later: spending for a card, whose purchases are
    /// missing, else moved) or it is in another currency (moved). One
    /// Kontofux knows no transactions of at all is kept by its balance, but
    /// for a card.
    fn classify_internal(&self, row: &Row, other: u32, filter: &Filter) -> Class {
        let Some(info) = self.account_info[other as usize] else { return Class::Ignored };
        if info.account_type == AccountType::Depot {
            // Its figures are its entries, not transactions.
            return Class::Ignored;
        }
        if info.balance.currency() != filter.currency {
            return Class::Moved(row.counterpart);
        }
        let card = info.account_type == AccountType::CreditCard;
        match filter.history_from[other as usize] {
            Some(from) if from <= row.day => return Class::Ignored,
            // One without any transactions is kept by its balance alone,
            // but a card's purchases are missing.
            None if !card => return Class::Ignored,
            _ => {}
        }
        if card && row.amount < 0 {
            Class::Category(row.category)
        } else {
            Class::Moved(row.counterpart)
        }
    }

    /// What a row of an excluded category counts as (see the module
    /// documentation).
    fn classify_excluded(&self, row: &Row, filter: &Filter) -> Class {
        let bill = self.bill_cards.get(row.bill as usize);
        let Some((possible, named)) = bill.filter(|_| filter.cards.any_card) else {
            return Class::Excluded(row.category);
        };
        let on_card = self.account_info[row.account as usize]
            .is_some_and(|account| account.account_type == AccountType::CreditCard);
        if on_card {
            // The payment as the card shows it, without its other side.
            return Class::Excluded(row.category);
        }
        // The cards whose purchases Kontofux knows by then.
        let known: Vec<u32> = possible
            .iter()
            .copied()
            .filter(|&card| filter.history_from[card as usize].is_some_and(|from| from <= row.day))
            .collect();
        // A card whose bank gives only purchases never books a payment to
        // pair the bill with: if all the bill may be for are such cards with
        // purchases then, it is for one of them.
        let silent = !known.is_empty()
            && known.len() == possible.len()
            && known.iter().all(|&card| !self.books_payments[card as usize]);
        if silent {
            return match known.as_slice() {
                _ if known.iter().all(|&card| filter.mask[card as usize]) => Class::Ignored,
                [card] => Class::Moved(Counterpart::Account(*card)),
                _ => Class::Moved(Counterpart::Unknown),
            };
        }
        // Cards that book their payments would have paired it: without its
        // other side, the bill may be for another card, so it is never
        // ignored, at most moved to the card.
        match known.as_slice() {
            // For a card not in Kontofux, or from before its history.
            [] => Class::Category(row.category),
            [card] if *named => Class::Moved(Counterpart::Account(*card)),
            _ => Class::Moved(Counterpart::Unknown),
        }
    }

    /// Whether a row of class `class` counts towards category `wanted`
    /// (it or one of its children).
    pub(super) fn counts_towards(&self, class: Option<Class>, wanted: u32) -> bool {
        match class {
            Some(Class::Category(c) | Class::Excluded(c)) if c != NONE => {
                c == wanted || self.node(c).parent == Some(wanted)
            }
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

    /// What the money of `row`, of class `class`, is; `None` if ignored.
    fn flow(&self, class: Class, row: &Row) -> Option<Flow> {
        Some(match class {
            Class::Ignored => return None,
            Class::Moved(_) | Class::Excluded(_) => Flow::Moved,
            Class::Category(NONE) if row.amount > 0 => Flow::Income,
            Class::Category(NONE) => Flow::Spending,
            Class::Category(c) => match self.node(c).role {
                CategoryRole::Income => Flow::Income,
                CategoryRole::Saving => Flow::Moved,
                // Excluded: a card bill that stands for its purchases.
                CategoryRole::Spending | CategoryRole::Excluded => Flow::Spending,
            },
        })
    }

    /// Whether `row` moves money to or from savings and investments, in any
    /// scope.
    pub(super) fn moves_savings(&self, row: &Row) -> bool {
        match row.counterpart {
            Counterpart::None => row.category != NONE && self.node(row.category).role == CategoryRole::Saving,
            counterpart => self.is_savings(counterpart),
        }
    }

    /// Adds `row` of `class` to `totals`; returns what it is.
    fn add(&self, totals: &mut Totals, row: &Row, class: Class) -> Option<Flow> {
        let flow = self.flow(class, row)?;
        let amount = i128::from(row.amount);
        match flow {
            Flow::Income => totals.earned += amount,
            Flow::Spending => {
                let category = match class {
                    Class::Category(c) if c != NONE => self.node(c).parent.unwrap_or(c),
                    _ => NONE,
                };
                *totals.spent.entry(category).or_default() -= amount;
                totals.refunds += amount.max(0);
            }
            Flow::Moved => {
                totals.moved_in += amount.max(0);
                totals.moved_out += (-amount).max(0);
            }
        }
        totals.count += 1;
        totals.pending += usize::from(row.pending);
        Some(flow)
    }

    /// The totals from `start` to `end` without the payments in `without`.
    fn totals(&self, filter: &Filter, start: Date, end: Date, without: &RarePayments) -> Totals {
        let mut totals = Totals::default();
        for row in self.rows_between(start, end).iter().filter(|row| !without.has(row)) {
            if let Some(class) = self.classify(row, filter) {
                self.add(&mut totals, row, class);
            }
        }
        for flow in self.depot_flows(filter, start, end).flows {
            add_moved(&mut totals, flow.amount);
        }
        totals
    }

    /// The totals from `start` to `end` with their lines.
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
            let Some(flow) = self.add(&mut sums.totals, row, class) else { continue };
            let Some((line, child)) = self.place(class, flow) else { continue };
            let amount = i128::from(row.amount);
            let (lines, amount) = match flow {
                Flow::Income => (&mut sums.income, amount),
                Flow::Spending => (&mut sums.spending, -amount),
                Flow::Moved if amount > 0 => (&mut sums.moved_in, amount),
                Flow::Moved => (&mut sums.moved_out, -amount),
            };
            let sum = lines.entry(line).or_default();
            sum.total.0 += amount;
            sum.total.1 += 1;
            if let Some(child) = child {
                let child = sum.children.entry(child).or_default();
                child.0 += amount;
                child.1 += 1;
            }
        }
        let depot_flows = self.depot_flows(filter, start, end);
        for flow in depot_flows.flows {
            add_moved(&mut sums.totals, flow.amount);
            let class = Class::Moved(flow.counterpart);
            let Some((line, child)) = self.place(class, Flow::Moved) else { continue };
            let lines = if flow.amount > 0 { &mut sums.moved_in } else { &mut sums.moved_out };
            let sum = lines.entry(line).or_default();
            sum.total.0 += flow.amount.abs();
            sum.total.1 += 1;
            if let Some(child) = child {
                let child = sum.children.entry(child).or_default();
                child.0 += flow.amount.abs();
                child.1 += 1;
            }
        }
        sums.moved_gap = depot_flows.gap;
        sums
    }

    pub(super) fn build_report(
        &self,
        filter: &Filter,
        index: usize,
        period: Period,
    ) -> Result<PeriodReport, MoneyError> {
        let currency = filter.currency;
        let sums = self.sums(filter, period.start, period.end);
        let totals = &sums.totals;
        let periods = filter.complete_before(index);
        let latest = &periods[periods.len().saturating_sub(MAX_USUAL_PERIODS)..];
        let history: Vec<Sums> =
            latest.iter().map(|previous| self.sums(filter, previous.start, previous.end)).collect();
        let is_current = index + 1 == filter.periods().len();
        let uncategorised_count = [&sums.income, &sums.spending]
            .iter()
            .filter_map(|lines| lines.get(&Line::Uncategorised))
            .map(|sum| sum.total.1)
            .sum();
        let (spending_by_category, refunds) = self.spending_lines(&sums, &history, currency)?;
        let mut income_by_category = self.lines(&sums.income, &history, |sums| &sums.income, currency)?;
        income_by_category.extend(refunds);
        finish_lines(&mut income_by_category);
        let mut types = (self.account_info.iter().zip(&filter.mask).filter(|&(_, &included)| included))
            .map(|(info, _)| info.map(|info| info.account_type))
            .filter(|&account_type| account_type != Some(AccountType::Depot))
            .peekable();

        Ok(PeriodReport {
            period_index: index,
            period,
            is_current,
            currency,
            income: money(totals.income(), currency)?,
            spending: money(totals.spending(), currency)?,
            moved_in: money(totals.moved_in, currency)?,
            moved_out: money(totals.moved_out, currency)?,
            moved_gap: sums.moved_gap,
            left_over: money(totals.left_over(), currency)?,
            refunds: money(totals.refunds, currency)?,
            invested: money(self.invested(filter, &period), currency)?,
            with_depots: (self.account_info.iter().zip(&filter.mask))
                .any(|(info, &included)| included && info.is_some_and(|i| i.account_type == AccountType::Depot)),
            saved: money(totals.saved(), currency)?,
            savings_rate_permille: savings_rate(totals.saved(), totals.income()),
            usual: self.usual_before(filter, index, &periods)?,
            complete_before: latest.len(),
            spending_by_category,
            income_by_category,
            moved_in_by_account: self.moved_lines(&sums.moved_in, currency)?,
            moved_out_by_account: self.moved_lines(&sums.moved_out, currency)?,
            uncategorised_count,
            transaction_count: totals.count,
            pending_count: totals.pending,
            pace: if is_current { self.pace(filter, &period, &periods, totals.spending())? } else { None },
            excluded_currencies: sums.other_currencies.into_iter().collect(),
            only_credit_cards: types.peek().is_some()
                && types.all(|account_type| account_type == Some(AccountType::CreditCard)),
        })
    }

    /// What was put into the scope's securities accounts in `period`:
    /// payments of trades that stay in the scope.
    fn invested(&self, filter: &Filter, period: &Period) -> i128 {
        let into_depot = |row: &Row| match row.counterpart {
            Counterpart::Account(other) => {
                self.account_info[other as usize].is_some_and(|info| info.account_type == AccountType::Depot)
            }
            Counterpart::None => row.trade != NONE,
            _ => false,
        };
        let inside: i128 = self
            .rows_between(period.start, period.end)
            .iter()
            .filter(|row| row.booked <= filter.end() && into_depot(row))
            .filter(|row| self.classify(row, filter) == Some(Class::Ignored))
            .map(|row| -i128::from(row.amount))
            .sum();
        let outside: i128 =
            self.depot_flows(filter, period.start, period.end).flows.iter().map(|flow| flow.amount).sum();
        inside + outside
    }

    /// What is usual from the complete `history` before period `index`.
    fn usual_before(&self, filter: &Filter, index: usize, history: &[Period]) -> Result<Option<Usual>, MoneyError> {
        let Some(period) = filter.periods().get(index).filter(|_| history.len() >= MIN_USUAL_PERIODS) else {
            return Ok(None);
        };
        let rare = self.rare_payments(filter, period.start);
        let totals: Vec<Totals> =
            history.iter().map(|previous| self.totals(filter, previous.start, previous.end, &rare)).collect();
        let usual = |value: &dyn Fn(&Totals) -> i128, rare: i128| -> Result<Option<UsualAmount>, MoneyError> {
            let Some(typical) = typical(&totals.iter().map(value).collect::<Vec<_>>()) else { return Ok(None) };
            let amount = money(typical.value + rare, filter.currency)?;
            Ok(Some(UsualAmount { amount, periods: typical.periods, since_change: typical.since_change }))
        };
        let (Some(income), Some(spending), Some(moved)) = (
            usual(&Totals::income, rare.sum(|flow, share| if flow == Flow::Income { share } else { 0 }))?,
            usual(&Totals::spending, rare.sum(|flow, share| if flow == Flow::Spending { -share } else { 0 }))?,
            usual(
                &|totals| totals.moved_in - totals.moved_out,
                rare.sum(|flow, share| if flow == Flow::Moved { share } else { 0 }),
            )?,
        ) else {
            return Ok(None);
        };
        // From the others, so the summary can't contradict itself.
        let minor = |usual: UsualAmount| i128::from(usual.amount.minor());
        let left_over = UsualAmount {
            amount: money(minor(income) - minor(spending) + minor(moved), filter.currency)?,
            periods: income.periods.max(spending.periods).max(moved.periods),
            since_change: income.since_change || spending.since_change || moved.since_change,
        };
        Ok(Some(Usual { income, spending, left_over, moved }))
    }

    /// The payments known before `day` that come every two months or less
    /// often and still do, each with the latest one's share of a month.
    pub(super) fn rare_payments(&self, filter: &Filter, day: Date) -> RarePayments {
        let shares: Vec<Option<(i128, i128)>> = self
            .recurring
            .iter()
            .map(|detected| {
                let series = &detected.series;
                (series.cadence.is_rare() && series.status != SeriesStatus::Ended && !series.salary)
                    .then(|| series.cadence.per_month())
            })
            .collect();
        let mut rare = HashMap::new();
        if shares.iter().all(Option::is_none) {
            return RarePayments(rare);
        }
        let known = self.rows.partition_point(|row| row.day < day);
        for row in &self.rows[..known] {
            let Some((numerator, denominator)) = shares.get(row.series as usize).copied().flatten() else { continue };
            let Some(class) = self.classify(row, filter) else { continue };
            if let Some(flow) = self.flow(class, row) {
                // The latest wins: rows are by day.
                let share = div_round(i128::from(row.amount) * numerator, denominator);
                rare.insert(row.series, (class, flow, share));
            }
        }
        RarePayments(rare)
    }

    fn pace(
        &self,
        filter: &Filter,
        period: &Period,
        history: &[Period],
        spent: i128,
    ) -> Result<Option<Pace>, MoneyError> {
        let elapsed = period.start.days_until(self.today).max(0);
        let by_this_day: Vec<i128> = history
            .iter()
            .map(|previous| {
                let end = previous.start.add_days(elapsed).min(previous.end);
                self.totals(filter, previous.start, end, &RarePayments::default()).spending()
            })
            .collect();
        let Some(typical) = typical(&by_this_day) else { return Ok(None) };
        Ok(Some(Pace {
            spent_so_far: money(spent, filter.currency)?,
            typical_by_this_day: money(typical.value, filter.currency)?,
        }))
    }

    /// Where the money of `flow` and `class` shows in its list: its
    /// top-level line and, if any, the child line within it. `None` if
    /// ignored.
    fn place(&self, class: Class, flow: Flow) -> Option<(Line, Option<Child>)> {
        let top = |c: u32| self.node(c).parent.unwrap_or(c);
        Some(match class {
            Class::Ignored => return None,
            Class::Category(NONE) => (Line::Uncategorised, None),
            Class::Category(c) if flow == Flow::Moved => (Line::Savings, Some(Child::Category(top(c)))),
            Class::Category(c) => (Line::Category(top(c)), self.node(c).parent.map(|_| Child::Category(c))),
            Class::Excluded(c) => (Line::OtherAccounts, Some(Child::Category(top(c)))),
            Class::Moved(counterpart) => {
                let line = if self.is_savings(counterpart) { Line::Savings } else { Line::OtherAccounts };
                (line, Some(Child::Account(counterpart)))
            }
        })
    }

    /// The spending list, and the refunds that belong to the income list
    /// because more came back than was spent in all.
    fn spending_lines(
        &self,
        sums: &Sums,
        history: &[Sums],
        currency: Currency,
    ) -> Result<(Vec<CategoryLine>, Option<CategoryLine>), MoneyError> {
        let mut lines = self.lines(&sums.spending, history, |sums| &sums.spending, currency)?;
        // A category with more refunded than spent: its surplus is income.
        let mut refunded: Vec<CategoryLine> = lines.extract_if(.., |line| line.amount.is_negative()).collect();
        let mut back = 0i128;
        for line in &mut refunded {
            line.amount = line.amount.checked_neg()?;
            back += i128::from(line.amount.minor());
            line.children.clear();
            line.average = None;
        }
        let count = refunded.iter().map(|line| line.count).sum();
        let refunds = (!refunded.is_empty())
            .then(|| -> Result<CategoryLine, MoneyError> {
                let amount = money(back, currency)?;
                let (kind, share_permille, average) = (LineKind::Refunds, None, None);
                Ok(CategoryLine { kind, amount, share_permille, average, count, children: refunded })
            })
            .transpose()?;
        finish_lines(&mut lines);
        Ok((lines, refunds))
    }

    /// One line per category in `lines`, with averages over `history`'s
    /// lines of the same list; [`finish_lines`] sorts them.
    fn lines(
        &self,
        lines: &Lines,
        history: &[Sums],
        list: impl Fn(&Sums) -> &Lines,
        currency: Currency,
    ) -> Result<Vec<CategoryLine>, MoneyError> {
        let average = |amount_of: &dyn Fn(&Lines) -> Option<i128>| -> Result<Option<Average>, MoneyError> {
            if history.len() < MIN_USUAL_PERIODS {
                return Ok(None);
            }
            // As trends and budgets count: a period with more refunded
            // than spent is one without spending.
            let sum: i128 = history.iter().map(|sums| amount_of(list(sums)).unwrap_or(0).max(0)).sum();
            let amount = money(div_round(sum, history.len() as i128), currency)?;
            Ok(Some(Average { amount, periods: history.len() }))
        };
        let mut result = Vec::with_capacity(lines.len());
        for (line, LineSum { total: (amount, count), children }) in lines {
            let mut child_lines = Vec::with_capacity(children.len());
            for (child, &(child_amount, child_count)) in children {
                child_lines.push(CategoryLine {
                    kind: self.child_kind(*child),
                    amount: money(child_amount, currency)?,
                    share_permille: None,
                    average: average(&|lines| lines.get(line)?.children.get(child).map(|&(amount, _)| amount))?,
                    count: child_count,
                    children: Vec::new(),
                });
            }
            sort_lines(&mut child_lines);
            result.push(CategoryLine {
                kind: self.line_kind(*line),
                amount: money(*amount, currency)?,
                share_permille: None,
                average: average(&|lines| lines.get(line).map(|sum| sum.total.0))?,
                count: *count,
                children: child_lines,
            });
        }
        Ok(result)
    }

    /// The lines of money moved in or out, without averages.
    fn moved_lines(&self, lines: &Lines, currency: Currency) -> Result<Vec<CategoryLine>, MoneyError> {
        let mut lines = self.lines(lines, &[], |sums| &sums.moved_in, currency)?;
        finish_lines(&mut lines);
        Ok(lines)
    }

    fn line_kind(&self, line: Line) -> LineKind {
        match line {
            Line::Category(c) => LineKind::Category(self.node(c).id),
            Line::Uncategorised => LineKind::Uncategorised,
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

/// Gives the lines above zero their share of these together, and sorts
/// them.
fn finish_lines(lines: &mut [CategoryLine]) {
    let total: i128 = lines.iter().map(|line| i128::from(line.amount.minor()).max(0)).sum();
    for line in lines.iter_mut() {
        let amount = i128::from(line.amount.minor());
        line.share_permille = share(amount, total).filter(|_| amount >= 0);
    }
    sort_lines(lines);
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

/// `saved / income` in thousandths, if income is positive.
/// Adds money moved by a trade with the scope's securities accounts (money
/// in above zero) to `totals`.
fn add_moved(totals: &mut Totals, amount: i128) {
    totals.moved_in += amount.max(0);
    totals.moved_out += (-amount).max(0);
}

fn savings_rate(saved: i128, income: i128) -> Option<i32> {
    (income > 0).then(|| div_round(saved * 1000, income).clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32)
}

/// `amount / total` in thousandths, if `total` is positive.
fn share(amount: i128, total: i128) -> Option<i32> {
    (total > 0).then(|| div_round(amount * 1000, total).clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32)
}

#[cfg(test)]
mod tests;
