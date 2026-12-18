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
// shortfall (`forecast`); this picks the few the current period should
// point out first.

use super::aggregate::PeriodReport;
use super::budgets::BudgetStatus;
use super::forecast::{Forecast, Shortfall};
use crate::Money;

/// The most items [`needs_attention`] lists.
pub const MAX_ATTENTION_ITEMS: usize = 3;

/// How urgent a warning is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AlertLevel {
    /// Getting close: a budget nearly used up or spent faster than the
    /// period allows.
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
            Attention::Budget(status) => status.pace.level().unwrap_or(AlertLevel::Approaching),
        }
    }
}

/// What of `report`'s period needs attention, the most urgent first, at
/// most [`MAX_ATTENTION_ITEMS`]: only the current period has any (a past
/// one can't be changed any more). Over a limit before approaching one;
/// among those the shortfall, then more spent than earned, then the
/// budgets by how far over (or how much used) they are.
pub fn needs_attention(report: &PeriodReport, budgets: &[BudgetStatus], forecast: Option<&Forecast>) -> Vec<Attention> {
    if !report.is_current {
        return Vec::new();
    }
    let mut items = Vec::new();
    if let Some(shortfall) = forecast.and_then(Forecast::shortfall) {
        items.push(Attention::Shortfall(shortfall));
    }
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
    use crate::reports::{BudgetPace, Month, Period, PeriodStart};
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

    fn forecast(balance_now: i64, due: &[(u32, i64)]) -> Forecast {
        Forecast {
            currency: Currency::EUR,
            period_end: date(30),
            days_left: 20,
            balance_now: eur(balance_now),
            due: due
                .iter()
                .map(|&(day, minor)| crate::reports::DuePayment {
                    date: date(day),
                    amount: eur(minor),
                    name: "Rent".into(),
                    category: None,
                    cadence: crate::reports::Cadence::Monthly,
                    key: crate::reports::SeriesKey {
                        payee: crate::reports::PayeeKey::Name("rent".into()),
                        direction: crate::reports::Direction::Out,
                        amount: eur(minor.abs()),
                    },
                })
                .collect(),
            due_in: eur(0),
            due_out: eur(0),
            ahead: Vec::new(),
            salary_overdue: false,
            projection: None,
            actual: vec![crate::reports::ForecastDay { date: date(10), balance: eur(balance_now) }],
        }
    }

    fn kinds(items: &[Attention]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Attention::Shortfall(shortfall) => format!("short {}", shortfall.amount.minor()),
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
        let shortfall = forecast(10_000, &[(12, -8_000), (15, -5_000), (20, 2_000)]).shortfall().unwrap();
        assert_eq!(shortfall, Shortfall { amount: eur(3_000), date: date(15) });
        assert_eq!(forecast(10_000, &[(12, -10_000)]).shortfall(), None, "exactly zero is not below it");
        let late = forecast(1_000, &[(3, -2_000)]).shortfall().unwrap();
        assert_eq!(late.date, date(10), "a late payment counts today");
        let overdrawn = forecast(-500, &[]).shortfall().unwrap();
        assert_eq!((overdrawn.amount, overdrawn.date), (eur(500), date(10)));
    }

    #[test]
    fn a_projection_decides_the_shortfall_day_by_day_and_an_overdue_salary_has_none() {
        let mut with_projection = forecast(10_000, &[(12, -50_000)]);
        let day = |day: u32, minor: i64| crate::reports::ProjectedDay {
            date: date(day),
            expected: eur(minor),
            low: eur(minor - 1_000),
            high: eur(minor + 1_000),
        };
        with_projection.projection = Some(crate::reports::Projection {
            expected_end: eur(400),
            low_end: eur(-600),
            high_end: eur(1_400),
            everyday_out: eur(1_000),
            per_day: None,
            periods: 3,
            days: vec![day(10, 10_000), day(11, -800), day(12, -1_200), day(13, 400)],
        });
        assert_eq!(with_projection.shortfall(), Some(Shortfall { amount: eur(1_200), date: date(11) }));
        with_projection.salary_overdue = true;
        assert_eq!(with_projection.shortfall(), None);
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

        let items = needs_attention(&report(-2_500, true), &budgets, Some(&forecast(100, &[(20, -700)])));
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
