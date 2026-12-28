/* alerts.rs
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

// Which figures of a period need the user's attention, and how urgently
// (design: docs/architecture.md, "Reports in the GNOME app"). The thresholds live where
// the figures are computed: a budget's pace (`budgets`), the forecast's
// lowest balances (`outlook`); this picks the few the current period should
// point out first.

use super::aggregate::PeriodReport;
use super::budgets::BudgetStatus;
use super::forecast::Shortfall;
use super::outlook::Outlook;
use crate::Money;

/// The most items [`needs_attention`] lists.
pub const MAX_ATTENTION_ITEMS: usize = 3;

/// How urgent a warning is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AlertLevel {
    /// Getting close: a budget nearly used up or spent faster than the
    /// period allows, or the balance expected below zero in the next period
    /// only (an estimate over that long is less sure).
    Approaching,
    /// Past a limit: a budget exceeded, more spent than received, or the
    /// balance expected below zero before the period ends.
    Over,
}

/// A figure of the current period that needs attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    /// The balance is expected to drop below zero before the period ends.
    Shortfall(Shortfall),
    /// It is expected to drop below zero only in the next period.
    NextShortfall(Shortfall),
    /// More spent than received so far, by `amount` (above zero): see
    /// [`PeriodReport::overspent`].
    Overspent { amount: Money },
    /// A budget nearly used up, spent too fast or exceeded (its pace says
    /// which).
    Budget(BudgetStatus),
}

impl Attention {
    pub fn level(&self) -> AlertLevel {
        match self {
            Attention::Shortfall(_) | Attention::Overspent { .. } => AlertLevel::Over,
            Attention::NextShortfall(_) => AlertLevel::Approaching,
            Attention::Budget(status) => status.pace.level().unwrap_or(AlertLevel::Approaching),
        }
    }
}

/// What of `report`'s period needs attention, the most urgent first, at
/// most [`MAX_ATTENTION_ITEMS`]: only the current period has any (a past
/// one can't be changed any more). Over a limit before approaching one;
/// among those the shortfall, then more spent than earned, then the
/// budgets by how far over (or how much used) they are; a shortfall in the
/// next period only before the budgets that approach their limit.
pub fn needs_attention(report: &PeriodReport, budgets: &[BudgetStatus], forecast: Option<&Outlook>) -> Vec<Attention> {
    if !report.is_current {
        return Vec::new();
    }
    let mut items = Vec::new();
    items.extend(forecast.and_then(Outlook::shortfall));
    items.extend(report.overspent().map(|amount| Attention::Overspent { amount }));
    let mut warned: Vec<&BudgetStatus> = budgets.iter().filter(|status| status.pace.level().is_some()).collect();
    // The most urgent first, then the furthest over or most used; the
    // budgets' order (as added) breaks ties.
    warned.sort_by_key(|status| {
        let over = (-i128::from(status.remaining.minor())).max(0);
        (std::cmp::Reverse(status.pace.level()), std::cmp::Reverse((over, status.used_permille())))
    });
    items.extend(warned.into_iter().map(|status| Attention::Budget(*status)));
    // Stable: the shortfall and the overspending stay ahead of over budgets.
    items.sort_by_key(|item| std::cmp::Reverse(item.level()));
    items.truncate(MAX_ATTENTION_ITEMS);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{BudgetPace, LowPoint, Month, Period, PeriodStart};
    use crate::{Currency, Date};

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn date(day: u32) -> Date {
        Date::new(2026, 11, day).unwrap()
    }

    fn report(left_over: i64, is_current: bool) -> PeriodReport {
        PeriodReport {
            period_index: 0,
            period: Period {
                start: date(1),
                end: date(30),
                start_kind: PeriodStart::Calendar,
                label_month: Month { year: 2026, month: 11 },
            },
            is_current,
            currency: Currency::EUR,
            income: eur(100_000),
            spending: eur(100_000 - left_over),
            moved_in: eur(0),
            moved_out: eur(0),
            moved_gap: None,
            left_over: eur(left_over),
            refunds: eur(0),
            invested: eur(0),
            with_depots: false,
            saved: eur(left_over),
            savings_rate_permille: None,
            usual: None,
            complete_before: 0,
            spending_by_category: Vec::new(),
            income_by_category: Vec::new(),
            moved_in_by_account: Vec::new(),
            moved_out_by_account: Vec::new(),
            uncategorised_count: 0,
            transaction_count: 0,
            pending_count: 0,
            pace: None,
            excluded_currencies: Vec::new(),
            only_credit_cards: false,
        }
    }

    fn budget(id: u64, spent: i64, available: i64, pace: BudgetPace) -> BudgetStatus {
        BudgetStatus {
            budget_id: id,
            category: id,
            limit: eur(available),
            carried: eur(0),
            credited: eur(0),
            available: eur(available),
            spent: eur(spent),
            remaining: eur(available - spent),
            pace,
            rollover: false,
            count: 1,
        }
    }

    /// A forecast whose lowest balance is `lowest` in the current and the
    /// next period, below zero from the 20th of each.
    fn forecast(lowest: [i64; 2]) -> Outlook {
        let period = |month: u32, lowest: i64| {
            let day = |day| Date::new(2026, month, day).unwrap();
            crate::reports::OutlookPeriod {
                start: day(1),
                end: day(30),
                lowest: LowPoint {
                    date: day(25),
                    balance: eur(lowest),
                    below_zero_from: (lowest < 0).then_some(day(20)),
                },
                expected_end: eur(0),
                low_end: eur(0),
                high_end: eur(0),
                coming_in: eur(0),
                going_out: eur(0),
            }
        };
        let periods = [period(11, lowest[0]), period(12, lowest[1])];
        Outlook {
            balance_now: eur(0),
            actual: Vec::new(),
            periods,
            start_of_next: periods[1].lowest,
            payments: Vec::new(),
            ahead: Vec::new(),
            days: Vec::new(),
            everyday_from: None,
            per_day: None,
            late_salary: None,
            lists: Vec::new(),
            list_missing: false,
            later_bills: Vec::new(),
        }
    }

    fn kinds(items: &[Attention]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Attention::Shortfall(shortfall) => format!("short {}", shortfall.amount.minor()),
                Attention::NextShortfall(shortfall) => format!("short later {}", shortfall.amount.minor()),
                Attention::Overspent { amount } => format!("overspent {}", amount.minor()),
                Attention::Budget(status) => format!("budget {} {:?}", status.budget_id, status.pace),
            })
            .collect()
    }

    #[test]
    fn levels_follow_the_budget_pace() {
        assert_eq!(BudgetPace::OnTrack.level(), None);
        assert_eq!(BudgetPace::AbovePace.level(), Some(AlertLevel::Approaching));
        assert_eq!(BudgetPace::Near.level(), Some(AlertLevel::Approaching));
        assert_eq!(BudgetPace::Over.level(), Some(AlertLevel::Over));
        assert!(AlertLevel::Over > AlertLevel::Approaching);
    }

    #[test]
    fn a_shortfall_is_the_lowest_balance_below_zero_from_the_first_day_below_it() {
        let point = |minor, from| LowPoint { date: date(25), balance: eur(minor), below_zero_from: from };
        let expected = Shortfall { amount: eur(3_000), date: date(15) };
        assert_eq!(point(-3_000, Some(date(15))).shortfall(), Some(expected));
        assert_eq!(point(0, None).shortfall(), None, "exactly zero is not below it");
    }

    #[test]
    fn a_shortage_in_the_next_period_warns_less_and_only_alone() {
        let budgets = [budget(1, 390, 400, BudgetPace::Near), budget(2, 450, 400, BudgetPace::Over)];
        let items = |lowest| needs_attention(&report(100, true), &budgets, Some(&forecast(lowest)));
        let next = items([100, -700]);
        assert_eq!(kinds(&next), ["budget 2 Over", "short later 700", "budget 1 Near"]);
        assert_eq!(next[1].level(), AlertLevel::Approaching);
        assert_eq!(kinds(&items([-600, -700])), ["short 600", "budget 2 Over", "budget 1 Near"]);
        assert_eq!(kinds(&items([0, 0])), ["budget 2 Over", "budget 1 Near"]);
    }

    #[test]
    fn only_the_current_period_needs_attention() {
        let budgets = [budget(1, 500, 400, BudgetPace::Over)];
        assert!(needs_attention(&report(-100, false), &budgets, None).is_empty());
        assert!(needs_attention(&report(100, true), &[budget(1, 10, 400, BudgetPace::OnTrack)], None).is_empty());
    }

    #[test]
    fn over_comes_before_approaching_and_at_most_three_are_listed() {
        let budgets = [
            budget(1, 380, 400, BudgetPace::Near),
            budget(2, 450, 400, BudgetPace::Over),
            budget(3, 200, 400, BudgetPace::AbovePace),
            budget(4, 900, 400, BudgetPace::Over),
            budget(5, 10, 400, BudgetPace::OnTrack),
        ];
        let items = needs_attention(&report(100, true), &budgets, None);
        assert_eq!(kinds(&items), ["budget 4 Over", "budget 2 Over", "budget 1 Near"]);

        let items = needs_attention(&report(-2_500, true), &budgets, Some(&forecast([-600, 100])));
        assert_eq!(kinds(&items), ["short 600", "overspent 2500", "budget 4 Over"]);
        assert!(items.iter().all(|item| item.level() == AlertLevel::Over));
    }

    #[test]
    fn approaching_budgets_are_ordered_by_how_much_is_used() {
        let budgets = [
            budget(1, 200, 400, BudgetPace::AbovePace),
            budget(2, 390, 400, BudgetPace::Near),
            // More left, but a larger share used.
            budget(3, 1_980, 2_000, BudgetPace::Near),
        ];
        let items = needs_attention(&report(100, true), &budgets, None);
        assert_eq!(kinds(&items), ["budget 3 Near", "budget 2 Near", "budget 1 AbovePace"]);
        assert_eq!(items[0].level(), AlertLevel::Approaching);
    }

    #[test]
    fn moving_money_to_own_accounts_is_no_overspending() {
        // 500 € more left the account than came in, all of it to savings:
        // left over is negative, but nothing was spent beyond the income.
        let moved = PeriodReport { moved_out: eur(60_000), saved: eur(10_000), ..report(-50_000, true) };
        assert!(needs_attention(&moved, &[], None).is_empty());
        // Money from them was received: fine while some of it is left.
        let fed = PeriodReport { moved_in: eur(12_000), saved: eur(-2_000), ..report(10_000, true) };
        assert!(needs_attention(&fed, &[], None).is_empty());
        let fed_too_little = PeriodReport { moved_in: eur(1_500), saved: eur(-2_000), ..report(-500, true) };
        assert_eq!(kinds(&needs_attention(&fed_too_little, &[], None)), ["overspent 500"]);
        let moved_and_overspent = PeriodReport { moved_out: eur(3_000), saved: eur(-2_000), ..report(-5_000, true) };
        assert_eq!(kinds(&needs_attention(&moved_and_overspent, &[], None)), ["overspent 2000"]);
    }

    #[test]
    fn a_credit_card_alone_is_never_overspent() {
        let card = PeriodReport { only_credit_cards: true, ..report(-5_000, true) };
        assert!(needs_attention(&card, &[], None).is_empty(), "its bill comes later");
    }
}
