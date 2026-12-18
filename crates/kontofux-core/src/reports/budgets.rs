/* budgets.rs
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

// Budgets over an `Analysis` (design: docs/architecture.md, "Reports engine"): how
// much of a category's limit a report period used.
//
// A budget covers its category and the category's children and applies
// per report period, whatever the period mode: a period's limit is the
// last `BudgetLimit` starting by the period's end (so a limit set in the
// current period applies to it even after periods moved, e.g. from salary
// periods to calendar months). Only limits in the scope's report currency
// count. Spent is the money out of the budget's categories less the money
// back (refunds) in the same period, never below zero: a refund credits
// the budget in the period it arrives, also when the purchase was in an
// earlier one (linking the two isn't attempted: banks give no reliable
// reference). Without rollover each period stands alone, so a refund
// beyond that period's spending is lost there; with rollover it adds to
// what is available (`credited`), and what is left of a period (or
// overspent) carries into the next, from the first period with a limit
// on.
//
// Budgets are for spending categories. One whose category later stops
// counting as spending (its role changed) is paused: left out of the
// figures and trends, listed by `paused_budgets` so the user can remove it
// (or change the role back, which resumes it as it was).
//
// How fast a budget is spent is judged without fixed costs: rent paid in
// full on the first day is neither nearly used up nor too fast.

use super::aggregate::{money, Class, Filter};
use super::alerts::AlertLevel;
use super::analysis::{Analysis, NONE};
use super::model::{Budget, CategoryRole};
use super::periods::Period;
use super::recurring::MIN_FORECAST_CONFIDENCE;
use super::scope::ReportScope;
use super::usual::typical;
use crate::{Currency, Money, MoneyError};

/// Points above the elapsed share of the period at which spending counts
/// as faster than the period allows, in thousandths.
const PACE_TOLERANCE_PERMILLE: i128 = 100;
/// From this share of what is available spent (in thousandths), a budget
/// of the current period is nearly used up.
pub const BUDGET_NEAR_PERMILLE: i128 = 900;
/// Suggestions are rounded up to this many major units.
const SUGGESTION_STEP_MAJOR: i128 = 10;

/// How a budget stands in one period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetStatus {
    pub budget_id: u64,
    pub category: u64,
    /// The period's limit.
    pub limit: Money,
    /// Carried over from the previous periods (rollover only; negative
    /// after overspending).
    pub carried: Money,
    /// Rollover only: refunds beyond this period's spending, which add to
    /// what is available.
    pub credited: Money,
    /// `limit + carried + credited`.
    pub available: Money,
    /// Money out of the category and its children less refunds, never
    /// below zero.
    pub spent: Money,
    /// `available - spent`; negative when over.
    pub remaining: Money,
    pub pace: BudgetPace,
    pub rollover: bool,
    /// Transactions counted in `spent`.
    pub count: usize,
}

/// How spending compares with a budget. Only the current period can be
/// [`BudgetPace::Near`] or [`BudgetPace::AbovePace`]: a past one either
/// kept to its budget or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetPace {
    OnTrack,
    /// In the current period: more of the budget used than of the period
    /// passed (by more than 10 points), but less than 90 %; payments that
    /// recur monthly or less often are left out on both sides.
    AbovePace,
    /// In the current period: at least 90 % of what is available used,
    /// not more; without recurring payments, like `AbovePace`.
    Near,
    /// More spent than available.
    Over,
}

impl BudgetPace {
    /// How urgent a warning about it is, if it needs one: approaching for
    /// a nearly used budget or spending faster than the period allows,
    /// over for an exceeded one.
    pub fn level(self) -> Option<AlertLevel> {
        match self {
            BudgetPace::OnTrack => None,
            BudgetPace::AbovePace | BudgetPace::Near => Some(AlertLevel::Approaching),
            BudgetPace::Over => Some(AlertLevel::Over),
        }
    }
}

impl BudgetStatus {
    /// How much of what is available is spent, in thousandths (above 1000
    /// when over); `None` with nothing available.
    pub fn used_permille(&self) -> Option<i64> {
        let available = i128::from(self.available.minor());
        (available > 0)
            .then(|| i128::from(self.spent.minor()).max(0) * 1000 / available)
            .map(|permille| i64::try_from(permille).unwrap_or(i64::MAX))
    }
}

/// A budget whose category no longer counts as spending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PausedBudget {
    pub budget_id: u64,
    pub category: u64,
}

/// What a budget for a category could be, from earlier periods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetSuggestion {
    /// What is usually spent per period (see `reports::usual`).
    pub typical: Money,
    /// `typical` rounded up to 10 major units.
    pub amount: Money,
    /// How many complete periods it is from (3 to 12).
    pub periods: usize,
}

/// One budget being computed.
struct Tracked<'a> {
    budget: &'a Budget,
    category: u32,
    carried: i128,
    /// Money out less money in, this period.
    net: i128,
    /// Of the money out, fixed costs: payments that recur monthly or less
    /// often.
    fixed: i128,
    count: usize,
    /// It had a limit in an earlier period (rollover starts there).
    started: bool,
}

/// The limit of `budget` in `period` in `currency`: the last one starting
/// by the period's end (a later one in the list wins a tie, though stored
/// limits never tie).
pub(super) fn limit_for(budget: &Budget, period: &Period, currency: Currency) -> Option<Money> {
    budget
        .limits
        .iter()
        .enumerate()
        .filter(|(_, limit)| limit.from <= period.end && limit.amount.currency() == currency)
        .max_by_key(|&(index, limit)| (limit.from, index))
        .map(|(_, limit)| limit.amount)
}

impl Analysis {
    /// How each budget stands in period `index` in `scope`, in the order
    /// the budgets were added; budgets without a limit in that period (or
    /// in the report currency), of deleted categories and paused ones are
    /// left out. `None` for an index out of range.
    pub fn budgets(&self, scope: ReportScope, index: usize) -> Option<Result<Vec<BudgetStatus>, MoneyError>> {
        let filter = self.filter(scope);
        let periods = filter.periods();
        let period = *periods.get(index)?;
        let mut tracked: Vec<Tracked<'_>> = self
            .budgets
            .iter()
            .filter_map(|budget| {
                let category = self.budget_category(budget)?;
                limit_for(budget, &period, filter.currency)?;
                Some(Tracked { budget, category, carried: 0, net: 0, fixed: 0, count: 0, started: false })
            })
            .collect();
        if tracked.is_empty() {
            return Some(Ok(Vec::new()));
        }
        // Which budgets each category counts towards: its own and its
        // parent's.
        let mut targets: Vec<Vec<usize>> = vec![Vec::new(); self.categories.len()];
        for (slot, t) in tracked.iter().enumerate() {
            targets[t.category as usize].push(slot);
        }
        for (index, node) in self.categories.iter().enumerate() {
            if let Some(parent) = node.parent {
                let parent_slots = targets[parent as usize].clone();
                targets[index].extend(parent_slots);
            }
        }

        // Rollover needs every period from a budget's first limit on.
        let first = tracked
            .iter()
            .filter(|t| t.budget.rollover)
            .filter_map(|t| {
                let from =
                    t.budget.limits.iter().filter(|l| l.amount.currency() == filter.currency).map(|l| l.from).min()?;
                Some(periods.partition_point(|p| p.end < from))
            })
            .min()
            .unwrap_or(index)
            .min(index);
        for (offset, current) in periods.iter().enumerate().take(index + 1).skip(first) {
            for t in &mut tracked {
                t.net = 0;
                t.fixed = 0;
                t.count = 0;
            }
            self.add_spent(&filter, current, &targets, &mut tracked);
            if offset == index {
                break;
            }
            for t in tracked.iter_mut().filter(|t| t.budget.rollover) {
                if let Some(limit) = limit_for(t.budget, current, filter.currency) {
                    t.started = true;
                    // A refund beyond the spending carries on in full.
                    t.carried += i128::from(limit.minor()) - t.net;
                }
            }
        }

        let is_current = index + 1 == periods.len();
        let elapsed = is_current.then(|| self.elapsed_permille(&period));
        Some(
            tracked
                .iter()
                .map(|t| {
                    let limit = limit_for(t.budget, &period, filter.currency).unwrap_or(Money::zero(filter.currency));
                    let carried = if t.budget.rollover && t.started { t.carried } else { 0 };
                    let spent = t.net.max(0);
                    let credited = if t.budget.rollover { (-t.net).max(0) } else { 0 };
                    let available = i128::from(limit.minor()) + carried + credited;
                    let fixed = t.fixed.min(spent);
                    Ok(BudgetStatus {
                        budget_id: t.budget.id,
                        category: t.budget.category_id,
                        limit,
                        carried: money(carried, filter.currency)?,
                        credited: money(credited, filter.currency)?,
                        available: money(available, filter.currency)?,
                        spent: money(spent, filter.currency)?,
                        remaining: money(available - spent, filter.currency)?,
                        pace: pace(spent - fixed, available - fixed, elapsed),
                        rollover: t.budget.rollover,
                        count: t.count,
                    })
                })
                .collect(),
        )
    }

    /// What a budget for `category` (with its children) could be in
    /// `scope`: what is usually spent (refunds lowering it, never below
    /// zero, as budgets count) per complete period before the current one,
    /// rounded up. `None` with fewer than three such periods or nothing
    /// usually spent, and for an unknown category.
    pub fn budget_suggestion(&self, scope: ReportScope, category: u64) -> Result<Option<BudgetSuggestion>, MoneyError> {
        let Some(&wanted) = self.category_index.get(&category) else { return Ok(None) };
        let filter = self.filter(scope);
        let current = self.current_period(scope);
        let rare = self.rare_payments(&filter, filter.periods()[current].start);
        let spent: Vec<i128> = filter
            .complete_before(current)
            .iter()
            .map(|period| {
                self.rows_between(period.start, period.end)
                    .iter()
                    .filter(|row| !rare.has(row) && self.counts_towards(self.classify(row, &filter), wanted))
                    .map(|row| -i128::from(row.amount))
                    .sum::<i128>()
                    .max(0)
            })
            .collect();
        let Some(usual) = typical(&spent) else { return Ok(None) };
        let typical = usual.value - rare.sum_of(|class| self.counts_towards(Some(class), wanted));
        if typical <= 0 {
            return Ok(None);
        }
        let step = SUGGESTION_STEP_MAJOR * 10i128.pow(filter.currency.exponent());
        let amount = (typical + step - 1) / step * step;
        Ok(Some(BudgetSuggestion {
            typical: money(typical, filter.currency)?,
            amount: money(amount, filter.currency)?,
            periods: usual.periods,
        }))
    }

    /// The budgets whose category no longer counts as spending, in the
    /// order they were added.
    pub fn paused_budgets(&self) -> Vec<PausedBudget> {
        self.budgets
            .iter()
            .filter(|budget| {
                self.category_index
                    .get(&budget.category_id)
                    .is_some_and(|&c| self.node(c).role != CategoryRole::Spending)
            })
            .map(|budget| PausedBudget { budget_id: budget.id, category: budget.category_id })
            .collect()
    }

    /// The index of `budget`'s category if the budget applies: the
    /// category exists and counts as spending.
    pub(super) fn budget_category(&self, budget: &Budget) -> Option<u32> {
        let index = *self.category_index.get(&budget.category_id)?;
        (self.node(index).role == CategoryRole::Spending).then_some(index)
    }

    /// Adds the money out (less the money in) of `period`'s rows to the
    /// budgets their category counts towards.
    fn add_spent(&self, filter: &Filter, period: &Period, targets: &[Vec<usize>], tracked: &mut [Tracked<'_>]) {
        for row in self.rows_between(period.start, period.end) {
            let Some(Class::Category(c)) = self.classify(row, filter) else {
                continue;
            };
            if c == NONE {
                continue;
            }
            let fixed = row.amount < 0
                && self.recurring.get(row.series as usize).is_some_and(|detected| {
                    let series = &detected.series;
                    series.cadence.is_monthly_or_longer() && series.confidence >= MIN_FORECAST_CONFIDENCE
                });
            for &slot in &targets[c as usize] {
                tracked[slot].net -= i128::from(row.amount);
                tracked[slot].fixed += if fixed { -i128::from(row.amount) } else { 0 };
                tracked[slot].count += 1;
            }
        }
    }

    /// How much of the current `period` has passed, today included, in
    /// thousandths (at most all of it).
    fn elapsed_permille(&self, period: &Period) -> i128 {
        let days = i128::from(period.days().max(1));
        let passed = i128::from(period.start.days_until(self.today) + 1).clamp(0, days);
        passed * 1000 / days
    }
}

/// How `spent` of `available` stands; `elapsed` (thousandths of the
/// period passed) only for the current period.
fn pace(spent: i128, available: i128, elapsed: Option<i128>) -> BudgetPace {
    if spent > available {
        return BudgetPace::Over;
    }
    match elapsed {
        Some(_) if available > 0 && spent * 1000 >= available * BUDGET_NEAR_PERMILLE => BudgetPace::Near,
        Some(elapsed) if available > 0 && spent * 1000 > available * (elapsed + PACE_TOLERANCE_PERMILLE) => {
            BudgetPace::AbovePace
        }
        _ => BudgetPace::OnTrack,
    }
}

#[cfg(test)]
mod tests;
