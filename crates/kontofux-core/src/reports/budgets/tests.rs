/* tests.rs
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

// Budgets on small hand-made histories, mostly in calendar months.

use super::*;
use crate::reports::{BuiltinCategory, CategoryRole, CategoryTrendPoint, PeriodMode, ReportDataError};
use crate::{AccountType, Database, Date, Transaction};

const GIRO: u64 = 1;
const OTHER: u64 = 2;

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// The default categories and two checking accounts, calendar months.
fn database() -> Database {
    let mut database = Database::empty();
    assert_eq!(database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(0)), GIRO);
    assert_eq!(database.add_account("Bank", "Other".to_string(), AccountType::Checking, eur(0)), OTHER);
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database
}

fn key(database: &Database, key: BuiltinCategory) -> u64 {
    database.categories().iter().find(|c| c.builtin == Some(key)).unwrap().id
}

/// Books `minor` (negative: money out) on `account` under `category`.
fn book(database: &mut Database, account_id: u64, category: u64, minor: i64, day: Date) {
    let id = database.transactions.len() as u64 + 1;
    database.transactions.push(Transaction {
        id,
        account_id,
        counterparty: "Shop".to_string(),
        amount: eur(minor),
        booking_date: day,
        category_id: Some(category),
        ..Transaction::default()
    });
}

fn statuses(analysis: &Analysis, scope: ReportScope, index: usize) -> Vec<BudgetStatus> {
    analysis.budgets(scope, index).expect("the period exists").expect("no overflow")
}

/// (limit, carried, available, spent, remaining) of the only budget.
fn figures(status: &BudgetStatus) -> (i64, i64, i64, i64, i64) {
    (
        status.limit.minor(),
        status.carried.minor(),
        status.available.minor(),
        status.spent.minor(),
        status.remaining.minor(),
    )
}

/// Spending on supermarkets in December to March; today is 20 March 2026.
fn four_months(spent: [i64; 4]) -> (Database, u64) {
    let mut database = database();
    let supermarket = key(&database, BuiltinCategory::Supermarket);
    let days = [date(2025, 12, 5), date(2026, 1, 5), date(2026, 2, 5), date(2026, 3, 5)];
    for (day, minor) in days.into_iter().zip(spent) {
        book(&mut database, GIRO, supermarket, -minor, day);
    }
    (database, supermarket)
}

/// 20 March 2026.
fn today() -> Date {
    date(2026, 3, 20)
}

#[test]
fn a_periods_limit_is_the_last_set_by_its_end_and_changes_keep_earlier_periods() {
    let (mut database, _) = four_months([1_000, 10_000, 20_000, 5_000]);
    let groceries = key(&database, BuiltinCategory::Groceries);
    database.set_budget(groceries, eur(30_000), date(2026, 1, 1), false).unwrap();
    database.set_budget(groceries, eur(15_000), date(2026, 3, 1), false).unwrap();
    let analysis = Analysis::build(&database, today());
    assert_eq!(analysis.periods(ReportScope::All).len(), 4);

    assert!(statuses(&analysis, ReportScope::All, 0).is_empty(), "December has no budget yet");
    let january = statuses(&analysis, ReportScope::All, 1);
    assert_eq!(january[0].category, groceries);
    assert_eq!(figures(&january[0]), (30_000, 0, 30_000, 10_000, 20_000), "a child's spending counts");
    assert_eq!(figures(&statuses(&analysis, ReportScope::All, 2)[0]), (30_000, 0, 30_000, 20_000, 10_000));
    assert_eq!(
        figures(&statuses(&analysis, ReportScope::All, 3)[0]),
        (15_000, 0, 15_000, 5_000, 10_000),
        "the new amount"
    );
    assert!(analysis.budgets(ReportScope::All, 4).is_none());

    let trend = analysis.category_trend(ReportScope::All, groceries, 3).unwrap();
    assert_eq!(
        trend,
        [
            CategoryTrendPoint { period_index: 1, complete: true, amount: eur(10_000), budget: Some(eur(30_000)) },
            CategoryTrendPoint { period_index: 2, complete: true, amount: eur(20_000), budget: Some(eur(30_000)) },
            CategoryTrendPoint { period_index: 3, complete: false, amount: eur(5_000), budget: Some(eur(15_000)) },
        ]
    );
}

#[test]
fn a_parent_budget_covers_its_children_and_refunds_lower_spending() {
    let mut database = database();
    let groceries = key(&database, BuiltinCategory::Groceries);
    let supermarket = key(&database, BuiltinCategory::Supermarket);
    let drugstore = key(&database, BuiltinCategory::Drugstore);
    let eating_out = key(&database, BuiltinCategory::EatingOut);
    let day = date(2026, 3, 2);
    book(&mut database, GIRO, supermarket, -8_000, day);
    book(&mut database, GIRO, supermarket, 1_000, day);
    book(&mut database, GIRO, drugstore, -2_000, day);
    book(&mut database, GIRO, groceries, -500, day);
    book(&mut database, GIRO, eating_out, -5_000, day);
    book(&mut database, OTHER, supermarket, -3_000, day);
    database.set_budget(groceries, eur(20_000), day, false).unwrap();
    database.set_budget(supermarket, eur(5_000), day, false).unwrap();
    let analysis = Analysis::build(&database, today());

    let all = statuses(&analysis, ReportScope::All, 0);
    assert_eq!(all.iter().map(|s| s.category).collect::<Vec<_>>(), [groceries, supermarket], "in the order added");
    assert_eq!((all[0].spent, all[0].count), (eur(12_500), 5));
    assert_eq!((all[1].spent, all[1].remaining, all[1].pace), (eur(10_000), eur(-5_000), BudgetPace::Over));

    let giro = statuses(&analysis, ReportScope::Account(GIRO), 0);
    assert_eq!((giro[0].spent, giro[1].spent), (eur(9_500), eur(7_000)), "only the scope's accounts");
}

#[test]
fn rollover_carries_what_is_left_and_what_was_overspent() {
    let (mut database, supermarket) = four_months([9_999, 6_000, 16_000, 2_000]);
    database.set_budget(supermarket, eur(10_000), date(2026, 1, 1), true).unwrap();
    let analysis = Analysis::build(&database, today());

    assert_eq!(
        figures(&statuses(&analysis, ReportScope::All, 1)[0]),
        (10_000, 0, 10_000, 6_000, 4_000),
        "starts with nothing"
    );
    let february = statuses(&analysis, ReportScope::All, 2);
    assert_eq!(figures(&february[0]), (10_000, 4_000, 14_000, 16_000, -2_000));
    assert_eq!(february[0].pace, BudgetPace::Over);
    assert_eq!(
        figures(&statuses(&analysis, ReportScope::All, 3)[0]),
        (10_000, -2_000, 8_000, 2_000, 6_000),
        "a negative carry"
    );

    // Without rollover each period stands alone.
    database.set_budget(supermarket, eur(10_000), date(2026, 3, 1), false).unwrap();
    let analysis = Analysis::build(&database, today());
    assert_eq!(figures(&statuses(&analysis, ReportScope::All, 3)[0]), (10_000, 0, 10_000, 2_000, 8_000));
}

#[test]
fn rollover_follows_amount_changes_from_a_mid_history_start() {
    let (mut database, supermarket) = four_months([9_999, 6_000, 16_000, 2_000]);
    database.set_budget(supermarket, eur(10_000), date(2026, 2, 1), true).unwrap();
    database.set_budget(supermarket, eur(20_000), date(2026, 3, 1), true).unwrap();
    let analysis = Analysis::build(&database, today());

    assert!(statuses(&analysis, ReportScope::All, 1).is_empty());
    assert_eq!(figures(&statuses(&analysis, ReportScope::All, 2)[0]), (10_000, 0, 10_000, 16_000, -6_000));
    assert_eq!(figures(&statuses(&analysis, ReportScope::All, 3)[0]), (20_000, -6_000, 14_000, 2_000, 12_000));
}

#[test]
fn the_pace_compares_the_share_spent_with_the_share_of_the_period_passed() {
    // 10 of March's 31 days have passed: 322 thousandths, so up to 42.2 %
    // of the budget is on track.
    let today = date(2026, 3, 10);
    let pace_of = |spent: i64| {
        let (mut database, supermarket) = four_months([0, 0, 90_000, spent]);
        database.set_budget(supermarket, eur(100_000), date(2026, 2, 1), false).unwrap();
        let analysis = Analysis::build(&database, today);
        let current = statuses(&analysis, ReportScope::All, analysis.current_period(ReportScope::All))[0].pace;
        let february = statuses(&analysis, ReportScope::All, 2)[0].pace;
        assert_eq!(february, BudgetPace::OnTrack, "past periods have no pace");
        current
    };

    assert_eq!(pace_of(42_200), BudgetPace::OnTrack);
    assert_eq!(pace_of(42_201), BudgetPace::AbovePace);
    assert_eq!(pace_of(89_999), BudgetPace::AbovePace);
    assert_eq!(pace_of(90_000), BudgetPace::Near, "90 % used");
    assert_eq!(pace_of(100_000), BudgetPace::Near, "all used, not over");
    assert_eq!(pace_of(100_001), BudgetPace::Over);
}

#[test]
fn the_pace_handles_periods_past_their_end_and_nothing_available() {
    assert_eq!(pace(50, 100, Some(1000)), BudgetPace::OnTrack);
    assert_eq!(pace(0, -10, Some(500)), BudgetPace::Over, "overspent before it started");
    assert_eq!(pace(-20, -10, Some(500)), BudgetPace::OnTrack, "refunds made up for it");
    assert_eq!(pace(10, 0, None), BudgetPace::Over);
    assert_eq!(pace(95, 100, None), BudgetPace::OnTrack, "a past period kept to its budget");
    assert_eq!(pace(95, 100, Some(1000)), BudgetPace::Near, "the last day of the current one");
}

#[test]
fn the_share_used_counts_refunds_as_nothing_and_needs_something_available() {
    let status = |spent: i64, available: i64| BudgetStatus {
        budget_id: 1,
        category: 1,
        limit: eur(available),
        carried: eur(0),
        credited: eur(0),
        available: eur(available),
        spent: eur(spent),
        remaining: eur(available - spent),
        pace: BudgetPace::OnTrack,
        rollover: false,
        count: 0,
    };
    assert_eq!(status(312, 400).used_permille(), Some(780));
    assert_eq!(status(500, 400).used_permille(), Some(1250));
    assert_eq!(status(-20, 400).used_permille(), Some(0));
    assert_eq!(status(10, 0).used_permille(), None);
}

#[test]
fn budgets_follow_the_period_mode() {
    let mut database = database();
    let groceries = key(&database, BuiltinCategory::Groceries);
    book(&mut database, GIRO, groceries, -1_000, date(2026, 1, 20));
    book(&mut database, GIRO, groceries, -2_000, date(2026, 3, 16));
    // Set in the period starting on 15 March.
    database.set_period_mode(PeriodMode::FixedDay(15)).unwrap();
    let fixed = Analysis::build(&database, today());
    let from = fixed.periods(ReportScope::All)[fixed.current_period(ReportScope::All)].start;
    assert_eq!(from, date(2026, 3, 15));
    database.set_budget(groceries, eur(10_000), from, false).unwrap();
    assert_eq!(
        statuses(&Analysis::build(&database, today()), ReportScope::All, fixed.current_period(ReportScope::All))[0]
            .spent,
        eur(2_000)
    );

    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    let calendar = Analysis::build(&database, today());
    let current = statuses(&calendar, ReportScope::All, calendar.current_period(ReportScope::All));
    assert_eq!(current.len(), 1, "the current month holds the day it was set");
    assert_eq!(current[0].limit, eur(10_000));
    assert!(
        statuses(&calendar, ReportScope::All, calendar.current_period(ReportScope::All) - 1).is_empty(),
        "February ended before"
    );
}

#[test]
fn limits_in_another_currency_and_budgets_of_deleted_categories_are_left_out() {
    let (mut database, supermarket) = four_months([0, 0, 0, 1_000]);
    let usd = Money::from_minor(10_000, Currency::new("USD").unwrap());
    database.set_budget(supermarket, usd, date(2026, 3, 1), false).unwrap();
    let analysis = Analysis::build(&database, today());
    assert!(statuses(&analysis, ReportScope::All, 3).is_empty());

    database.budgets[0].category_id = 9_999;
    database.budgets[0].limits[0].amount = eur(10_000);
    assert!(statuses(&Analysis::build(&database, today()), ReportScope::All, 3).is_empty());
}

#[test]
fn suggestions_take_what_is_usual_rounded_up_and_need_three_complete_periods() {
    let (mut database, supermarket) = four_months([12_000, 7_000, 7_001, 500]);
    let groceries = key(&database, BuiltinCategory::Groceries);

    // Starting on the 5th, December is incomplete: January and February.
    let two = Analysis::build(&database, today());
    assert_eq!(two.budget_suggestion(ReportScope::All, groceries).unwrap(), None, "two complete periods");

    // December starts on the earliest transaction (1st): three complete
    // periods before March.
    database.transactions.make_mut(0).booking_date = date(2025, 12, 1);
    let complete = Analysis::build(&database, today());
    let suggestion = complete.budget_suggestion(ReportScope::All, groceries).unwrap().unwrap();
    assert_eq!(
        suggestion,
        BudgetSuggestion { typical: eur(7_001), amount: eur(8_000), periods: 3 },
        "70.01 rounded up to 80"
    );
    assert_eq!(complete.budget_suggestion(ReportScope::All, supermarket).unwrap(), Some(suggestion));

    let eating_out = key(&database, BuiltinCategory::EatingOut);
    assert_eq!(complete.budget_suggestion(ReportScope::All, eating_out).unwrap(), None, "nothing spent");
    assert_eq!(complete.budget_suggestion(ReportScope::All, 9_999).unwrap(), None);
    let (mut round, _) = four_months([1_000, 10_000, 10_000, 0]);
    round.transactions.make_mut(0).booking_date = date(2025, 12, 1);
    let suggestion = Analysis::build(&round, today()).budget_suggestion(ReportScope::All, groceries);
    assert_eq!(suggestion.unwrap().unwrap().amount, eur(10_000), "already round");
}

#[test]
fn a_yearly_payment_is_suggested_with_its_share_of_a_month() {
    let mut database = database();
    let insurance = key(&database, BuiltinCategory::Insurance);
    for day in [date(2024, 4, 1), date(2025, 4, 1)] {
        book(&mut database, GIRO, insurance, -60_000, day);
    }

    let suggestion = Analysis::build(&database, today()).budget_suggestion(ReportScope::All, insurance);

    let suggestion = suggestion.unwrap().unwrap();
    assert_eq!((suggestion.typical, suggestion.amount), (eur(5_000), eur(5_000)), "not the 0 of a usual month");
}

#[test]
fn rent_paid_in_full_needs_no_attention_but_other_spending_beside_it_does() {
    let mut database = database();
    let housing = key(&database, BuiltinCategory::Housing);
    for month in [10, 11, 12, 1, 2, 3] {
        let year = if month >= 10 { 2025 } else { 2026 };
        book(&mut database, GIRO, housing, -95_000, date(year, month, 2));
    }
    let pace_with = |database: &mut Database, limit: i64| {
        database.set_budget(housing, eur(limit), date(2025, 10, 1), false).unwrap();
        statuses(&Analysis::build(database, date(2026, 3, 10)), ReportScope::All, 5)[0].pace
    };

    assert_eq!(pace_with(&mut database, 95_000), BudgetPace::OnTrack, "all of it used, by the rent");
    assert_eq!(pace_with(&mut database, 130_000), BudgetPace::OnTrack, "73 % used after a third of the month");
    assert_eq!(pace_with(&mut database, 94_000), BudgetPace::Over);

    database.transactions.make_mut(0).counterparty = "Shop".to_string();
    let id = database.transactions.len() as u64 + 1;
    let repair = Transaction {
        id,
        counterparty: "Handwerker".to_string(),
        amount: eur(-20_000),
        ..(*database.transactions[5]).clone()
    };
    database.transactions.push(repair);
    assert_eq!(pace_with(&mut database, 130_000), BudgetPace::AbovePace, "200 of the 350 beside the rent");
    assert_eq!(pace_with(&mut database, 116_000), BudgetPace::Near, "200 of 210");
}

#[test]
fn a_budget_whose_category_stops_counting_as_spending_is_paused_until_it_does_again() {
    let (mut database, supermarket) = four_months([10_000, 10_000, 10_000, 4_000]);
    let groceries = key(&database, BuiltinCategory::Groceries);
    let id = database.set_budget(supermarket, eur(20_000), date(2025, 12, 1), true).unwrap();
    let before = statuses(&Analysis::build(&database, today()), ReportScope::All, 3);

    database.set_category_role(groceries, CategoryRole::Saving).unwrap();
    let analysis = Analysis::build(&database, today());

    assert!(statuses(&analysis, ReportScope::All, 3).is_empty(), "left out of the figures");
    assert_eq!(analysis.paused_budgets(), [PausedBudget { budget_id: id, category: supermarket }]);
    let trend = analysis.category_trend(ReportScope::All, supermarket, 2).unwrap();
    assert!(trend.iter().all(|point| point.budget.is_none()), "no budget line: {trend:?}");
    assert_eq!(
        database.set_budget(supermarket, eur(30_000), date(2026, 3, 1), true),
        Err(ReportDataError::NotSpendingCategory),
        "it can't be changed while paused"
    );
    let mut removed = database.clone();
    assert!(removed.remove_budget(id), "but it can be removed");
    assert!(Analysis::build(&removed, today()).paused_budgets().is_empty());

    // Changing the role back resumes it as it was.
    database.set_category_role(groceries, CategoryRole::Spending).unwrap();
    let analysis = Analysis::build(&database, today());
    assert!(analysis.paused_budgets().is_empty());
    let after = statuses(&analysis, ReportScope::All, 3);
    assert_eq!(after.iter().map(figures).collect::<Vec<_>>(), before.iter().map(figures).collect::<Vec<_>>());
}

#[test]
fn a_refund_a_period_later_credits_the_budget_then() {
    // 500 spent in January (100 over a 400 budget), 300 back in February,
    // 50 spent in March.
    let (mut database, supermarket) = four_months([0, 50_000, -30_000, 5_000]);
    database.set_budget(supermarket, eur(40_000), date(2026, 1, 1), false).unwrap();
    let analysis = Analysis::build(&database, today());
    let february = &statuses(&analysis, ReportScope::All, 2)[0];
    assert_eq!(figures(february), (40_000, 0, 40_000, 0, 40_000), "never below zero, the rest is lost");
    assert_eq!(february.credited, eur(0));
    assert_eq!(february.pace, BudgetPace::OnTrack);
    assert_eq!(figures(&statuses(&analysis, ReportScope::All, 3)[0]), (40_000, 0, 40_000, 5_000, 35_000));
    let trend = analysis.category_trend(ReportScope::All, supermarket, 3).unwrap();
    assert_eq!(trend.iter().map(|p| p.amount.minor()).collect::<Vec<_>>(), [50_000, 0, 5_000], "as budgets count");

    // With rollover the refund counts in full: in February it adds to what
    // is available, and it carries on.
    database.set_budget(supermarket, eur(40_000), date(2026, 1, 1), true).unwrap();
    let analysis = Analysis::build(&database, today());
    let february = &statuses(&analysis, ReportScope::All, 2)[0];
    assert_eq!(figures(february), (40_000, -10_000, 60_000, 0, 60_000));
    assert_eq!(february.credited, eur(30_000));
    let march = &statuses(&analysis, ReportScope::All, 3)[0];
    assert_eq!(figures(march), (40_000, 60_000, 100_000, 5_000, 95_000), "January to March: 1,200 less 200 spent");
    assert_eq!(march.credited, eur(0));
}

#[test]
fn a_suggestion_counts_a_period_with_more_refunded_than_spent_as_nothing_spent() {
    // 300 back in January, 100 spent in December and February. Budgets
    // count January as 0, so does the suggestion.
    let (mut database, supermarket) = four_months([10_000, -30_000, 10_000, 0]);
    database.transactions.make_mut(0).booking_date = date(2025, 12, 1);
    let analysis = Analysis::build(&database, today());
    let suggestion = analysis.budget_suggestion(ReportScope::All, supermarket).unwrap().unwrap();
    assert_eq!((suggestion.typical, suggestion.periods), (eur(10_000), 3));
}
