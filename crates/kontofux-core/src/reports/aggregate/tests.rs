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

// Report figures on small hand-made histories in calendar months.

use super::*;
use crate::reports::{BuiltinCategory, PeriodMode, PeriodOwner, TransferCounterpart};
use crate::BookingStatus;
use crate::{AccountType, Database, Transaction};

const GIRO_IBAN: &str = "DE89370400440532013000";
const SAVINGS_IBAN: &str = "DE02120300000000202051";
const GIRO: u64 = 1;
const SAVINGS: u64 = 2;

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// The default categories, a checking (1) and a savings account (2),
/// calendar-month periods.
fn database() -> Database {
    let mut database = Database::empty();
    let giro = database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(0));
    let savings = database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(0));
    assert_eq!((giro, savings), (GIRO, SAVINGS));
    database.account_mut(GIRO).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database
}

fn tx(account_id: u64, counterparty: &str, purpose: &str, minor: i64, day: Date) -> Transaction {
    Transaction {
        account_id,
        counterparty: counterparty.to_string(),
        purpose: purpose.to_string(),
        amount: eur(minor),
        booking_date: day,
        ..Transaction::default()
    }
}

/// Adds `tx` without touching balances (amounts may be extreme).
fn push(database: &mut Database, mut tx: Transaction) -> u64 {
    let id = database.transactions.iter().map(|t| t.id).max().unwrap_or(0) + 1;
    tx.id = id;
    database.transactions.push(tx);
    id
}

/// A valid German IBAN for account number `account`.
fn iban(account: u64) -> String {
    let bban = format!("50010517{account:010}");
    let remainder = format!("{bban}131400").bytes().fold(0u64, |r, b| (r * 10 + u64::from(b - b'0')) % 97);
    format!("DE{:02}{bban}", 98 - remainder)
}

fn key(database: &Database, key: BuiltinCategory) -> u64 {
    database.categories().iter().find(|c| c.builtin == Some(key)).unwrap().id
}

fn report(analysis: &Analysis, scope: ReportScope, index: usize) -> PeriodReport {
    analysis.period_report(scope, index).expect("the period exists").expect("no overflow")
}

/// Salary, groceries with a refund, savings, an own transfer and
/// uncategorised money in February 2026.
fn february() -> Database {
    let mut database = database();
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day(1)));
    push(&mut database, tx(GIRO, "REWE Markt", "", -10_000, day(3)));
    push(&mut database, tx(GIRO, "REWE Markt", "Erstattung", 2_000, day(4)));
    push(&mut database, tx(GIRO, "Fondsbank", "Sparplan", -50_000, day(5)));
    let out = Transaction { counterparty_iban: Some(SAVINGS_IBAN.to_string()), ..tx(GIRO, "Me", "", -20_000, day(6)) };
    push(&mut database, out);
    let back = Transaction { counterparty_iban: Some(GIRO_IBAN.to_string()), ..tx(SAVINGS, "Me", "", 20_000, day(6)) };
    push(&mut database, back);
    push(&mut database, tx(GIRO, "Some Person", "Danke", -3_000, day(7)));
    push(&mut database, tx(GIRO, "Oma", "Geburtstag", 1_000, day(8)));
    database
}

#[test]
fn income_and_spending_are_gross_by_direction() {
    let database = february();
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let groceries = key(&database, BuiltinCategory::Groceries);
    let supermarket = key(&database, BuiltinCategory::Supermarket);
    let income = key(&database, BuiltinCategory::Income);
    let savings = key(&database, BuiltinCategory::SavingsInvestments);

    let report = report(&analysis, ReportScope::All, analysis.current_period(ReportScope::All));

    assert!(report.is_current);
    assert_eq!(report.currency, Currency::EUR);
    assert_eq!(report.income, eur(303_000), "salary, the refund and uncategorised money in");
    assert_eq!(report.spending, eur(63_000), "groceries, the savings plan and uncategorised money out");
    assert_eq!(report.left_over, eur(240_000));
    assert_eq!(report.refunds, eur(2_000));
    assert_eq!((report.moved_in, report.moved_out), (eur(0), eur(50_000)), "the transfer cancels out");
    assert_eq!(report.saved, eur(290_000), "real income 301,000 less purchases net of the refund 11,000");
    assert_eq!(report.savings_rate_permille, Some(963));
    assert_eq!(report.uncategorised_count, 2);
    assert_eq!(report.transaction_count, 6);
    assert_eq!(report.average, None);

    let spending = &report.spending_by_category;
    let kinds: Vec<LineKind> = spending.iter().map(|line| line.kind).collect();
    assert_eq!(kinds, [LineKind::Savings, LineKind::Category(groceries), LineKind::Uncategorised]);
    assert_eq!((spending[0].amount, spending[0].children[0].kind), (eur(50_000), LineKind::Category(savings)));
    assert_eq!((spending[1].amount, spending[1].count, spending[1].share_permille), (eur(10_000), 1, Some(159)));
    assert_eq!(
        (spending[1].children[0].kind, spending[1].children[0].amount),
        (LineKind::Category(supermarket), eur(10_000))
    );
    assert_eq!(spending[2].amount, eur(3_000));
    let income_lines = &report.income_by_category;
    let kinds: Vec<LineKind> = income_lines.iter().map(|line| line.kind).collect();
    assert_eq!(kinds, [LineKind::Category(income), LineKind::Refunds, LineKind::Uncategorised]);
    assert_eq!(income_lines[1].amount, eur(2_000));
    assert_eq!(
        (income_lines[1].children[0].kind, income_lines[1].children[0].amount),
        (LineKind::Category(groceries), eur(2_000))
    );
}

#[test]
fn a_refund_larger_than_the_spending_is_income_and_spending_stays_positive() {
    // The user's case: more money back in a spending category than spent.
    let mut database = database();
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day(1)));
    push(&mut database, tx(GIRO, "Zalando SE", "Bestellung", -20_000, day(3)));
    push(&mut database, tx(GIRO, "Zalando SE", "Retoure", 90_000, day(5)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let shopping = key(&database, BuiltinCategory::Shopping);
    let index = analysis.current_period(ReportScope::All);

    let report = report(&analysis, ReportScope::Account(GIRO), index);

    assert_eq!(report.spending, eur(20_000), "never below zero");
    assert_eq!(report.income, eur(390_000), "the refund is money in");
    assert_eq!(report.left_over, eur(370_000), "the balance change");
    assert_eq!(report.refunds, eur(90_000));
    assert_eq!(report.saved, eur(370_000));
    assert_eq!(report.savings_rate_permille, Some(1_233), "of the real income 300,000");
    let refunds = report.income_by_category.iter().find(|l| l.kind == LineKind::Refunds).unwrap();
    assert_eq!((refunds.amount, refunds.children[0].kind), (eur(90_000), LineKind::Category(shopping)));
    let spent = report.spending_by_category.iter().find(|l| l.kind == LineKind::Category(shopping)).unwrap();
    assert_eq!(spent.amount, eur(20_000));
    assert!(report.spending_by_category.iter().chain(&report.income_by_category).all(|l| !l.amount.is_negative()));

    let back = Selection::Category { id: shopping, direction: Some(Direction::In) };
    assert_eq!(analysis.drill_down(ReportScope::All, index, back).len(), 1, "the refund, under its category");
    assert_eq!(analysis.drill_down(ReportScope::All, index, Selection::Refunds).len(), 1);
    let both = Selection::Category { id: shopping, direction: None };
    assert_eq!(analysis.drill_down(ReportScope::All, index, both).len(), 2);
}

#[test]
fn moves_between_own_accounts_cancel_in_the_scope_and_show_outside_it() {
    let mut database = february();
    // Back from savings later in the month.
    let day = date(2026, 2, 15);
    let out = Transaction { counterparty_iban: Some(GIRO_IBAN.to_string()), ..tx(SAVINGS, "Me", "", -5_000, day) };
    push(&mut database, out);
    let back = Transaction { counterparty_iban: Some(SAVINGS_IBAN.to_string()), ..tx(GIRO, "Me", "", 5_000, day) };
    push(&mut database, back);
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let index = analysis.current_period(ReportScope::All);
    let savings_account = TransferCounterpart::Account(SAVINGS);

    let giro = report(&analysis, ReportScope::Account(GIRO), index);
    assert_eq!((giro.moved_out, giro.moved_in), (eur(70_000), eur(5_000)), "the savings plan and the savings account");
    assert_eq!(giro.spending, eur(83_000), "all money out");
    assert_eq!(giro.income, eur(308_000), "all money in");
    let left_over: i64 = database.transactions.iter().filter(|t| t.account_id == GIRO).map(|t| t.amount.minor()).sum();
    assert_eq!(giro.left_over, eur(left_over), "the balance change");
    assert_eq!(giro.saved, eur(290_000), "the same as with all accounts: moving money isn't saving or spending");
    assert_eq!(giro.savings_rate_permille, Some(963));
    let to_savings = giro.spending_by_category.iter().find(|l| l.kind == LineKind::Savings).unwrap();
    assert_eq!(to_savings.amount, eur(70_000));
    assert!(to_savings
        .children
        .iter()
        .any(|c| c.kind == LineKind::Account(savings_account) && c.amount == eur(20_000)));
    let from_savings = giro.income_by_category.iter().find(|l| l.kind == LineKind::Savings).unwrap();
    assert_eq!(from_savings.amount, eur(5_000));
    let out = Selection::Account { account: savings_account, direction: Direction::Out };
    assert_eq!(analysis.drill_down(ReportScope::Account(GIRO), index, out).len(), 1);
    assert_eq!(analysis.drill_down(ReportScope::Account(GIRO), index, Selection::Savings(Direction::In)).len(), 1);

    let savings = report(&analysis, ReportScope::Account(SAVINGS), index);
    assert_eq!((savings.income, savings.spending), (eur(20_000), eur(5_000)));
    assert_eq!((savings.moved_in, savings.moved_out), (eur(20_000), eur(5_000)));
    assert_eq!(savings.savings_rate_permille, None, "no real income");
    let from = savings.income_by_category.iter().map(|l| l.kind).collect::<Vec<_>>();
    assert_eq!(from, [LineKind::OtherAccounts], "a checking account isn't savings");

    let all = report(&analysis, ReportScope::All, index);
    assert_eq!((all.moved_in, all.moved_out), (eur(0), eur(50_000)), "only the savings plan leaves Kontofux");
    assert!(analysis.drill_down(ReportScope::All, index, out).is_empty());
}

#[test]
fn excluded_categories_are_left_out_and_pending_entries_count() {
    let mut database = february();
    let card = key(&database, BuiltinCategory::CreditCardStatement);
    push(
        &mut database,
        Transaction { category_id: Some(card), ..tx(GIRO, "Bank", "Abrechnung", -40_000, date(2026, 2, 9)) },
    );
    let pending = push(
        &mut database,
        Transaction { status: BookingStatus::Pending, ..tx(GIRO, "REWE Markt", "", -500, date(2026, 2, 19)) },
    );
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let index = analysis.current_period(ReportScope::All);

    let report = report(&analysis, ReportScope::All, index);

    assert_eq!(report.spending, eur(63_500));
    assert_eq!(report.pending_count, 1);
    assert_eq!(report.transaction_count, 7);
    assert!(analysis.drill_down(ReportScope::All, index, Selection::Spending).contains(&pending));
}

#[test]
fn other_currencies_are_left_out_and_named() {
    let mut database = february();
    let usd = Currency::new("USD").unwrap();
    push(
        &mut database,
        Transaction { amount: Money::from_minor(-9_999, usd), ..tx(GIRO, "Shop", "", 0, date(2026, 2, 10)) },
    );
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let report = report(&analysis, ReportScope::All, analysis.current_period(ReportScope::All));

    assert_eq!(report.currency, Currency::EUR);
    assert_eq!(report.spending, eur(63_000));
    assert_eq!(report.excluded_currencies, [usd]);
}

#[test]
fn transactions_are_counted_per_scope_in_every_currency() {
    let mut database = february();
    let usd = Currency::new("USD").unwrap();
    push(
        &mut database,
        Transaction { amount: Money::from_minor(-9_999, usd), ..tx(GIRO, "Shop", "", 0, date(2026, 2, 10)) },
    );
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let on_giro = database.transactions.iter().filter(|tx| tx.account_id == GIRO).count();

    assert_eq!(analysis.transaction_count(ReportScope::All), database.transactions.len());
    assert_eq!(analysis.transaction_count(ReportScope::Account(GIRO)), on_giro);
    assert_eq!(analysis.transaction_count(ReportScope::Account(99)), 0, "an unknown account");
    assert_eq!(Analysis::build(&self::database(), date(2026, 2, 20)).transaction_count(ReportScope::All), 0);
}

#[test]
fn the_report_currency_is_the_most_common_one_in_the_scope() {
    let mut database = database();
    let usd = Currency::new("USD").unwrap();
    for day in 1..=3 {
        push(
            &mut database,
            Transaction { amount: Money::from_minor(-100, usd), ..tx(SAVINGS, "Shop", "", 0, date(2026, 2, day)) },
        );
    }
    push(&mut database, tx(GIRO, "Shop", "", -100, date(2026, 2, 1)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    assert_eq!(analysis.report_currency(ReportScope::All), usd);
    assert_eq!(analysis.report_currency(ReportScope::Account(GIRO)), Currency::EUR);
    assert_eq!(analysis.report_currency(ReportScope::Group(999)), Currency::EUR, "no accounts");
    let empty = Analysis::build(&Database::empty(), date(2026, 2, 20));
    assert_eq!(empty.report_currency(ReportScope::All), Currency::EUR);
}

#[test]
fn savings_rates_round_and_need_income() {
    assert_eq!(savings_rate(2, 3), Some(667));
    assert_eq!(savings_rate(1, 3), Some(333));
    assert_eq!(savings_rate(-1, 2_000), Some(-1), "-0.5 rounds away from zero");
    assert_eq!(savings_rate(-200, 100), Some(-2_000));
    assert_eq!(savings_rate(100, 0), None);
    assert_eq!(savings_rate(100, -50), None);
    assert_eq!(share(1, 3), Some(333));
    assert_eq!(share(5, 0), None);
}

/// Four months of salary and groceries; today is 20 March 2026.
fn four_months(first_day: u32) -> Database {
    let mut database = database();
    for (day, minor) in [
        (date(2025, 12, first_day), -1_000),
        (date(2025, 12, 10), -2_000),
        (date(2025, 12, 25), -9_000),
        (date(2026, 1, 5), -3_000),
        (date(2026, 1, 15), -4_000),
        (date(2026, 2, 3), -6_000),
        (date(2026, 2, 21), -1_000),
        (date(2026, 3, 2), -500),
        (date(2026, 3, 19), -700),
    ] {
        push(&mut database, tx(GIRO, "REWE Markt", "", minor, day));
    }
    for month in [(2025, 12), (2026, 1), (2026, 2)] {
        push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, date(month.0, month.1, 28)));
    }
    database
}

#[test]
fn averages_need_two_complete_previous_periods() {
    let database = four_months(1);
    let analysis = Analysis::build(&database, date(2026, 3, 20));
    let groceries = key(&database, BuiltinCategory::Groceries);
    assert_eq!(analysis.periods(ReportScope::All).len(), 4);

    assert_eq!(report(&analysis, ReportScope::All, 1).average, None, "one previous period");
    let february = report(&analysis, ReportScope::All, 2);
    assert_eq!(
        february.average,
        Some(Averages { periods: 2, income: eur(300_000), spending: eur(9_500), left_over: eur(290_500) })
    );
    assert_eq!(february.spending_by_category[0].kind, LineKind::Category(groceries));
    assert_eq!(february.spending_by_category[0].average, Some(eur(9_500)));
    assert_eq!(february.spending_by_category[0].children[0].average, Some(eur(9_500)));

    let march = report(&analysis, ReportScope::All, 3);
    let average = march.average.unwrap();
    assert_eq!((average.periods, average.spending), (3, eur(8_667)), "26,000 / 3 rounded");

    // A first month that starts before the earliest transaction is
    // incomplete and doesn't count.
    let partial = Analysis::build(&four_months(5), date(2026, 3, 20));
    assert_eq!(report(&partial, ReportScope::All, 2).average, None);
    assert_eq!(report(&partial, ReportScope::All, 3).average.unwrap().periods, 2);
}

#[test]
fn an_account_with_a_shorter_history_has_no_empty_periods_in_its_averages() {
    let mut database = four_months(1);
    // The card's bank gave transactions from 1 January only.
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    for (day, minor) in [(date(2026, 1, 1), -4_000), (date(2026, 2, 9), -2_000), (date(2026, 3, 4), -1_000)] {
        push(&mut database, tx(card, "Zalando", "", minor, day));
    }
    let analysis = Analysis::build(&database, date(2026, 3, 20));
    let fashion =
        match analysis.period_report(ReportScope::Account(card), 3).unwrap().unwrap().spending_by_category[0].kind {
            LineKind::Category(id) => Some(id),
            _ => None,
        };

    let march = report(&analysis, ReportScope::Account(card), 3);
    let average = march.average.unwrap();
    assert_eq!((average.periods, average.spending), (2, eur(3_000)), "January and February, not an empty December");
    assert_eq!(march.pace.unwrap().typical_by_this_day, eur(3_000), "median of 4,000 and 2,000 by day 20");
    let suggestion = analysis.budget_suggestion(ReportScope::Account(card), fashion.unwrap()).unwrap().unwrap();
    assert_eq!(suggestion.periods, 2);

    // All accounts: from the earliest transaction of any, as before.
    assert_eq!(report(&analysis, ReportScope::All, 3).average.unwrap().periods, 3);
    let bank = database.account_groups[0].id;
    assert_eq!(report(&analysis, ReportScope::Group(bank), 3).average.unwrap().periods, 3);
}

#[test]
fn the_pace_is_the_median_spent_by_the_same_day() {
    let analysis = Analysis::build(&four_months(1), date(2026, 3, 20));

    let march = report(&analysis, ReportScope::All, 3);

    // By day 20: December 3,000, January 7,000, February 6,000.
    assert_eq!(march.pace, Some(Pace { spent_so_far: eur(1_200), typical_by_this_day: eur(6_000) }));
    assert_eq!(report(&analysis, ReportScope::All, 2).pace, None, "only for the current period");
}

#[test]
fn trends_and_drill_downs_follow_the_periods() {
    let database = four_months(1);
    let analysis = Analysis::build(&database, date(2026, 3, 20));
    let groceries = key(&database, BuiltinCategory::Groceries);
    let supermarket = key(&database, BuiltinCategory::Supermarket);

    let trend = analysis.trend(ReportScope::All, 2).unwrap();
    assert_eq!(trend.iter().map(|p| p.period_index).collect::<Vec<_>>(), [2, 3]);
    assert_eq!((trend[0].income, trend[0].spending, trend[0].left_over), (eur(300_000), eur(7_000), eur(293_000)));
    assert_eq!(trend[1].savings_rate_permille, None);
    assert_eq!(analysis.trend(ReportScope::All, usize::MAX).unwrap().len(), 4);
    assert!(analysis.trend(ReportScope::All, 0).unwrap().is_empty());

    let expected = [(0, eur(12_000)), (1, eur(7_000)), (2, eur(7_000)), (3, eur(1_200))]
        .map(|(period_index, amount)| CategoryTrendPoint { period_index, amount, budget: None });
    assert_eq!(analysis.category_trend(ReportScope::All, groceries, 10).unwrap(), expected);
    assert_eq!(analysis.category_trend(ReportScope::All, supermarket, 10).unwrap(), expected);
    assert!(analysis.category_trend(ReportScope::All, 9_999, 10).unwrap().is_empty());

    let march_groceries =
        analysis.drill_down(ReportScope::All, 3, Selection::Category { id: groceries, direction: None });
    assert_eq!(march_groceries.len(), 2);
    assert_eq!(analysis.drill_down(ReportScope::All, 3, Selection::Income), Vec::<u64>::new());
    assert_eq!(analysis.drill_down(ReportScope::All, 0, Selection::Income).len(), 1);
    assert!(analysis.drill_down(ReportScope::All, 99, Selection::Income).is_empty());
    assert!(analysis.period_report(ReportScope::All, 99).is_none());
}

#[test]
fn every_amount_lands_in_exactly_one_figure() {
    let mut database = four_months(1);
    for row in february().transactions.iter().cloned() {
        push(&mut database, row);
    }
    let analysis = Analysis::build(&database, date(2026, 3, 20));

    for scope in [ReportScope::All, ReportScope::Account(GIRO), ReportScope::Account(SAVINGS)] {
        let mut figures = 0i128;
        for index in 0..analysis.periods(ReportScope::All).len() {
            let r = report(&analysis, scope, index);
            figures += i128::from(r.left_over.minor());
        }
        let total: i128 = database
            .transactions
            .iter()
            .filter(|t| match scope {
                ReportScope::Account(id) => t.account_id == id,
                _ => true,
            })
            // Transfers between two accounts in the scope cancel out.
            .filter(|t| !(scope == ReportScope::All && t.counterparty == "Me"))
            .map(|t| i128::from(t.amount.minor()))
            .sum();
        assert_eq!(figures, total, "{scope:?}");
    }
}

#[test]
fn category_lines_add_up_to_the_totals() {
    let mut database = four_months(1);
    for row in february().transactions.iter().cloned() {
        push(&mut database, row);
    }
    // A refund larger than the purchases.
    push(&mut database, tx(GIRO, "Zalando SE", "Retoure", 12_000, date(2026, 2, 12)));
    push(&mut database, tx(GIRO, "Zalando SE", "Bestellung", -2_000, date(2026, 2, 13)));
    push(
        &mut database,
        Transaction { status: BookingStatus::Pending, ..tx(GIRO, "Shell", "", -6_000, date(2026, 3, 19)) },
    );
    let analysis = Analysis::build(&database, date(2026, 3, 20));

    for scope in [ReportScope::All, ReportScope::Account(GIRO), ReportScope::Account(SAVINGS)] {
        let trend = analysis.trend(scope, usize::MAX).unwrap();
        assert_eq!(trend.len(), analysis.periods(ReportScope::All).len());
        for (index, point) in trend.iter().enumerate() {
            let r = report(&analysis, scope, index);
            let sum = |lines: &[CategoryLine]| lines.iter().map(|l| l.amount.minor()).sum::<i64>();
            assert_eq!(sum(&r.spending_by_category), r.spending.minor(), "{scope:?} {index}");
            assert_eq!(sum(&r.income_by_category), r.income.minor(), "{scope:?} {index}");
            for line in r.spending_by_category.iter().chain(&r.income_by_category) {
                let children: usize = line.children.iter().map(|c| c.count).sum();
                assert!(children <= line.count && line.children.iter().all(|c| c.children.is_empty()));
            }
            assert_eq!((point.income, point.spending, point.left_over), (r.income, r.spending, r.left_over));
            assert_eq!((point.saved, point.savings_rate_permille), (r.saved, r.savings_rate_permille));
            let lines: usize = r.spending_by_category.iter().chain(&r.income_by_category).map(|l| l.count).sum();
            let uncategorised = r
                .spending_by_category
                .iter()
                .chain(&r.income_by_category)
                .filter(|l| l.kind == LineKind::Uncategorised);
            assert_eq!(uncategorised.map(|l| l.count).sum::<usize>(), r.uncategorised_count);
            assert!(lines <= r.transaction_count);
        }
    }
    let february = report(&analysis, ReportScope::All, 2);
    let clothing = key(&database, BuiltinCategory::Shopping);
    let line = february.spending_by_category.iter().find(|l| l.kind == LineKind::Category(clothing)).unwrap();
    assert_eq!(line.amount, eur(2_000), "money out only");
    let refunds = february.income_by_category.iter().find(|l| l.kind == LineKind::Refunds).unwrap();
    assert_eq!(refunds.amount, eur(14_000), "Zalando's and REWE's");
    assert_eq!(report(&analysis, ReportScope::All, 3).pending_count, 1);
}

#[test]
fn an_overflowing_sum_is_an_error() {
    let mut database = database();
    push(&mut database, tx(GIRO, "Oma", "", i64::MAX, date(2026, 2, 1)));
    push(&mut database, tx(GIRO, "Opa", "", i64::MAX, date(2026, 2, 2)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    assert_eq!(analysis.period_report(ReportScope::All, 0), Some(Err(MoneyError::Overflow)));
    assert_eq!(analysis.trend(ReportScope::All, 1), Err(MoneyError::Overflow));
}

#[test]
fn an_empty_database_has_one_empty_period() {
    let analysis = Analysis::build(&Database::empty(), date(2026, 2, 20));

    let report = report(&analysis, ReportScope::All, 0);

    assert!(report.is_current);
    assert_eq!((report.income, report.spending, report.transaction_count), (eur(0), eur(0), 0));
    assert!(report.spending_by_category.is_empty() && report.pace.is_none() && report.average.is_none());
}

#[test]
fn a_large_history_is_analysed_quickly() {
    let mut database = database();
    let start = date(2016, 11, 1);
    let merchants = ["REWE Markt GmbH", "ALDI SUED", "Stadtwerke", "Some Person", "PayPal Europe", "Shell"];
    database.transactions = (0..100_000u64)
        .map(|i| {
            let day = start.add_days((i * 3_650 / 100_000) as i64);
            let account_id = if i % 10 == 0 { SAVINGS } else { GIRO };
            if i % 10 == 5 {
                // Money in from 500 payers (with IBANs) for salary detection
                // to sift through.
                let payer = i / 10 % 500;
                return Transaction {
                    id: i + 1,
                    counterparty_iban: Some(iban(payer)),
                    ..tx(GIRO, &format!("Kunde {payer}"), "Rechnung", (i % 50_000) as i64 + 1, day)
                };
            }
            Transaction {
                id: i + 1,
                ..tx(
                    account_id,
                    merchants[i as usize % merchants.len()],
                    "Kartenzahlung",
                    -((i % 9_000) as i64) - 1,
                    day,
                )
            }
        })
        .collect();
    let first_id = database.transactions.len() as u64 + 1;
    for (id, month) in (first_id..).zip(0..120) {
        let (year, month) = crate::reports::salary::add_months(2016, 11, month);
        let day = crate::reports::PayDay::DayOfMonth { day: 31, shift: crate::reports::Shift::Earlier }
            .date_in(year as i32, month);
        database.transactions.push(Transaction {
            id,
            transaction_code: Some("153".to_string()),
            ..tx(GIRO, "ACME GmbH", "Gehalt", 350_000, day)
        });
    }
    database.set_period_mode(PeriodMode::Salary).unwrap();
    // Three report cycles in use, and payments marked by hand.
    database.set_scope_period_mode(PeriodOwner::Account(SAVINGS), Some(PeriodMode::CalendarMonth)).unwrap();
    let bank = database.account_groups[0].id;
    database.set_scope_period_mode(PeriodOwner::Group(bank), Some(PeriodMode::FixedDay(15))).unwrap();
    for (index, merchant) in merchants.iter().enumerate() {
        let manual = crate::reports::ManualRecurring {
            key: crate::reports::SeriesKey {
                payee: crate::reports::PayeeKey::Name(crate::reports::salary::name_key(merchant)),
                direction: Direction::Out,
                amount: eur(1_000 * (index as i64 + 1)),
            },
            cadence: crate::reports::Cadence::Monthly,
            next: None,
            transaction: index as u64 + 1,
        };
        database.set_manual_recurring(None, manual).unwrap();
    }
    let today = date(2026, 11, 17);
    let groceries = key(&database, BuiltinCategory::Groceries);
    database.set_budget(groceries, eur(40_000), start, true).unwrap();
    database.set_budget(key(&database, BuiltinCategory::Supermarket), eur(30_000), start, false).unwrap();

    let started = std::time::Instant::now();
    let analysis = Analysis::build(&database, today);
    let built = started.elapsed();
    let current = analysis.current_period(ReportScope::All);
    let report = report(&analysis, ReportScope::All, current);
    let _ = analysis.period_report(ReportScope::Account(GIRO), current / 2).unwrap().unwrap();
    let trend = analysis.trend(ReportScope::All, usize::MAX).unwrap();
    let _ = analysis.category_trend(ReportScope::All, groceries, usize::MAX).unwrap();
    let budgets = analysis.budgets(ReportScope::All, current).unwrap().unwrap();
    let _ = analysis.budget_suggestion(ReportScope::All, groceries).unwrap();
    let uncategorised = analysis.uncategorised_groups(ReportScope::All, 200).unwrap();
    let recurring = analysis.recurring(ReportScope::All).unwrap();
    let forecast = analysis.forecast(ReportScope::All).unwrap().expect("a checking account");
    let _ = analysis.forecast(ReportScope::Account(SAVINGS)).unwrap();
    let _ = analysis.trend(ReportScope::Group(bank), usize::MAX).unwrap();
    let elapsed = started.elapsed();

    assert!(recurring.series.iter().any(|s| s.name == "ACME GmbH" && s.salary), "{:?}", recurring.series.len());
    assert!(forecast.projection.is_some());

    assert_eq!(budgets.len(), 2);
    assert!(uncategorised.total_groups > 0);

    assert_eq!(analysis.salary().anchor_candidate().unwrap().name, "ACME GmbH");
    assert!(analysis.periods(ReportScope::All).len() >= 119, "{}", analysis.periods(ReportScope::All).len());
    assert_eq!(analysis.periods(ReportScope::All)[current].start, date(2026, 10, 30), "the latest salary");
    assert_eq!(trend.len(), analysis.periods(ReportScope::All).len());
    assert!(report.transaction_count > 0);
    // Release builds take a fraction of this (see the plan's budget).
    let limit = if cfg!(debug_assertions) { 10 } else { 1 };
    assert!(elapsed.as_secs() < limit, "built in {built:?}, queried until {elapsed:?}");
}

/// A checking account paid a salary on the 28th of every month from March
/// to October 2026 and a credit card in its own group with purchases
/// around the turn of October; all accounts in calendar months. Returns
/// the card's and its group's ids.
fn salary_and_card() -> (Database, u64, u64) {
    let mut database = database();
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    let cards = database.account_groups.iter().find(|g| g.name == "Cards").unwrap().id;
    for month in 3..=10 {
        let salary = Transaction {
            counterparty_iban: Some(iban(77)),
            ..tx(GIRO, "ACME GmbH", "Gehalt", 300_000, date(2026, month, 28))
        };
        push(&mut database, salary);
    }
    for (day, minor) in [(date(2026, 10, 25), -10_000), (date(2026, 10, 30), -4_000), (date(2026, 11, 2), -5_000)] {
        push(&mut database, tx(card, "Zalando SE", "", minor, day));
    }
    (database, card, cards)
}

#[test]
fn each_scope_follows_its_own_report_cycle() {
    let (mut database, card, cards) = salary_and_card();
    database.set_scope_period_mode(PeriodOwner::Account(GIRO), Some(PeriodMode::Salary)).unwrap();
    database.set_scope_period_mode(PeriodOwner::Group(cards), Some(PeriodMode::FixedDay(15))).unwrap();
    let today = date(2026, 11, 17);
    let analysis = Analysis::build(&database, today);

    let current_start = |scope| {
        let periods = analysis.periods(scope);
        periods[analysis.current_period(scope)].start
    };
    assert_eq!(analysis.period_mode(ReportScope::All), PeriodMode::CalendarMonth);
    assert_eq!(current_start(ReportScope::All), date(2026, 11, 1));
    assert_eq!(analysis.period_mode(ReportScope::Account(GIRO)), PeriodMode::Salary);
    assert_eq!(current_start(ReportScope::Account(GIRO)), date(2026, 10, 28), "the latest salary");
    assert!(analysis.next_salary(ReportScope::Account(GIRO)).is_some());
    assert_eq!(analysis.next_salary(ReportScope::All), None, "calendar months expect no salary");
    // The card follows its group; the savings account all accounts.
    assert_eq!(current_start(ReportScope::Group(cards)), date(2026, 11, 15));
    assert_eq!(current_start(ReportScope::Account(card)), date(2026, 11, 15));
    assert_eq!(current_start(ReportScope::Account(SAVINGS)), date(2026, 11, 1));
    // Unknown scopes follow all accounts.
    assert_eq!(current_start(ReportScope::Group(999)), date(2026, 11, 1));
}

#[test]
fn a_card_in_salary_periods_follows_the_salary_on_another_account() {
    let (mut database, card, _) = salary_and_card();
    database.set_scope_period_mode(PeriodOwner::Account(card), Some(PeriodMode::Salary)).unwrap();
    let fashion = {
        let analysis = Analysis::build(&database, date(2026, 11, 17));
        report(&analysis, ReportScope::Account(card), analysis.current_period(ReportScope::Account(card)))
            .spending_by_category[0]
            .kind
    };
    let LineKind::Category(fashion) = fashion else { panic!("a category: {fashion:?}") };
    database.set_budget(fashion, eur(20_000), date(2026, 10, 28), false).unwrap();
    let today = date(2026, 11, 17);
    let analysis = Analysis::build(&database, today);
    let scope = ReportScope::Account(card);
    let index = analysis.current_period(scope);
    let period = analysis.periods(scope)[index];
    let next = analysis.next_salary(scope).expect("salary periods");

    assert_eq!(period.start, date(2026, 10, 28), "the salary arrived on the checking account");
    assert_eq!(period.end, next.expected.add_days(-1));
    let current = report(&analysis, scope, index);
    assert_eq!(current.spending, eur(9_000), "since the salary, not since 1 November");
    let budget = &analysis.budgets(scope, index).unwrap().unwrap()[0];
    assert_eq!((budget.spent, budget.limit), (eur(9_000), eur(20_000)));
    let forecast = analysis.forecast(scope).unwrap().expect("a credit card");
    assert_eq!(forecast.period_end, period.end, "until the next salary");
    assert_eq!(analysis.trend(scope, usize::MAX).unwrap().len(), analysis.periods(scope).len());
    let trend = analysis.category_trend(scope, fashion, usize::MAX).unwrap();
    assert_eq!(trend.last().map(|point| point.amount), Some(eur(9_000)));

    // All accounts still count calendar months.
    let all = ReportScope::All;
    let november = report(&analysis, all, analysis.current_period(all));
    assert_eq!(november.period.start, date(2026, 11, 1));
    assert_eq!(november.spending, eur(5_000));
}

#[test]
fn money_paid_into_a_securities_account_is_saved_not_spent() {
    let mut database = database();
    let depot = database.add_account("Bank", "Depot".to_string(), AccountType::Depot, eur(0));
    database.account_mut(depot).unwrap().iban = Some(iban(3));
    let buy = Transaction { counterparty_iban: Some(iban(3)), ..tx(GIRO, "Broker", "Kauf", -50_000, date(2026, 2, 5)) };
    push(&mut database, buy);
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let giro = report(&analysis, ReportScope::Account(GIRO), analysis.current_period(ReportScope::Account(GIRO)));

    let to_savings = giro.spending_by_category.iter().find(|line| line.kind == LineKind::Savings).unwrap();
    assert_eq!(to_savings.amount, eur(50_000));
    assert_eq!(to_savings.children[0].kind, LineKind::Account(TransferCounterpart::Account(depot)));
}

/// The last banking day of each month from `first` to `last` of 2026, when
/// the salary below arrives.
fn salary_days(first: u32, last: u32) -> impl Iterator<Item = Date> {
    let rule = crate::reports::PayDay::DayOfMonth { day: 31, shift: crate::reports::Shift::Earlier };
    (first..=last).map(move |month| rule.date_in(2026, month))
}

/// Salary periods from the last banking day of `first` (2026) to 17
/// December: each has 3,000 € salary and 600 € of the partner's share of
/// the rent in, 1,200 € rent and 900 € of card payments out and 300 € moved
/// to savings. On the days in `rebalanced`, 28,800 € come from the savings
/// account and go on to a broker.
fn salaried(first: u32, rebalanced: &[Date]) -> Database {
    let mut database = database();
    database.set_period_mode(PeriodMode::Salary).unwrap();
    let to = |iban: &str, tx: Transaction| Transaction { counterparty_iban: Some(iban.to_string()), ..tx };
    for day in salary_days(first, 11) {
        push(&mut database, to(&iban(900), tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day)));
        push(&mut database, to(&iban(901), tx(GIRO, "Kim Partner", "Anteil Miete", 60_000, day.add_days(3))));
        push(&mut database, to(&iban(902), tx(GIRO, "Hausverwaltung", "Miete", -120_000, day.add_days(4))));
        push(&mut database, to(SAVINGS_IBAN, tx(GIRO, "Me", "", -30_000, day.add_days(5))));
        push(&mut database, to(GIRO_IBAN, tx(SAVINGS, "Me", "", 30_000, day.add_days(5))));
        for week in 1..=3 {
            push(&mut database, tx(GIRO, "REWE Markt", "", -30_000, day.add_days(5 * week)));
        }
    }
    for &day in rebalanced {
        push(&mut database, to(GIRO_IBAN, tx(SAVINGS, "Me", "", -2_880_000, day)));
        push(&mut database, to(SAVINGS_IBAN, tx(GIRO, "Me", "", 2_880_000, day)));
        push(&mut database, tx(GIRO, "Scalable Capital", "Einzahlung", -2_880_000, day.add_days(1)));
    }
    database
}

const MID_DECEMBER: Date = Date::new(2026, 12, 17).unwrap();

#[test]
fn a_fixed_salary_gives_every_period_the_same_real_figures_whatever_passes_through() {
    let moves = [date(2026, 7, 10), date(2026, 9, 10), date(2026, 11, 10)];
    let analysis = Analysis::build(&salaried(1, &moves), MID_DECEMBER);

    for scope in [ReportScope::All, ReportScope::Account(GIRO)] {
        let trend = analysis.trend(scope, usize::MAX).unwrap();
        assert_eq!(trend.len(), 11, "one period per salary");
        for point in &trend {
            assert_eq!((point.real_income, point.saved), (eur(360_000), eur(150_000)), "{scope:?} {point:?}");
        }
    }
    let giro = report(&analysis, ReportScope::Account(GIRO), 10);
    assert_eq!(giro.average.unwrap().periods, 6);
    assert_eq!(report(&analysis, ReportScope::All, 10).average.unwrap().income, eur(360_000));
}

#[test]
#[ignore = "R5: the averages of one account count money moved between own accounts as income and spending"]
fn money_passing_through_an_account_is_no_average_income_or_spending() {
    // Three times in half a year, or once in the 90 days a first sync reads.
    let half_year = salaried(1, &[date(2026, 7, 10), date(2026, 9, 10), date(2026, 11, 10)]);
    let first_sync = salaried(9, &[date(2026, 11, 10)]);
    for (database, periods) in [(half_year, 6), (first_sync, 2)] {
        let analysis = Analysis::build(&database, MID_DECEMBER);
        let scope = ReportScope::Account(GIRO);

        let average = report(&analysis, scope, analysis.current_period(scope)).average.unwrap();

        assert_eq!(average.periods, periods);
        assert_eq!((average.income, average.spending), (eur(360_000), eur(210_000)), "{periods} periods");
    }
}

#[test]
#[ignore = "R5: securities trades without a depot entry count as income and spending"]
fn securities_trades_the_depot_has_no_entry_for_are_moved_not_earned_or_spent() {
    let mut database = database();
    database.add_account("Bank", "Depot".to_string(), AccountType::Depot, eur(0));
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "Depotbank", "Wertpapierabrechnung Verkauf IE00B4L5Y983", 1_500_000, day(5)));
    push(&mut database, tx(GIRO, "Depotbank", "Wertpapierabrechnung Kauf LU0290358497", -1_500_000, day(6)));
    let analysis = Analysis::build(&database, day(20));

    let report = report(&analysis, ReportScope::All, 0);

    assert_eq!((report.moved_in, report.moved_out), (eur(1_500_000), eur(1_500_000)));
    assert!(report.income_by_category.iter().all(|line| line.kind == LineKind::Savings));
}

#[test]
#[ignore = "R5: an account fed from the user's other accounts always reads as overspent"]
fn an_account_fed_from_another_one_is_not_overspent_while_it_has_money_left() {
    // A household account: 1,500 € by standing order, 1,400 € spent.
    let mut database = database();
    let household = database.add_account("Bank", "Household".to_string(), AccountType::Checking, eur(0));
    let fed =
        Transaction { counterparty_iban: Some(GIRO_IBAN.into()), ..tx(household, "Me", "", 150_000, date(2026, 2, 1)) };
    push(&mut database, fed);
    push(&mut database, tx(household, "REWE Markt", "", -140_000, date(2026, 2, 10)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let report = report(&analysis, ReportScope::Account(household), 0);

    assert_eq!(report.left_over, eur(10_000));
    assert_eq!(crate::reports::needs_attention(&report, &[], None), [], "no “1,400 € more spent than received”");
}

#[test]
#[ignore = "R5: a salary taken back counts as spending and halves the savings rate"]
fn a_salary_taken_back_and_paid_again_counts_once() {
    let mut database = database();
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day(2)));
    let salary = key(&database, BuiltinCategory::Salary);
    push(
        &mut database,
        Transaction { category_id: Some(salary), ..tx(GIRO, "ACME GmbH", "Storno Gehalt", -300_000, day(3)) },
    );
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day(4)));
    push(&mut database, tx(GIRO, "REWE Markt", "", -150_000, day(5)));
    let analysis = Analysis::build(&database, day(20));

    let point = analysis.trend(ReportScope::All, 1).unwrap()[0];

    assert_eq!(point.saved, eur(150_000));
    assert_eq!((point.real_income, point.savings_rate_permille), (eur(300_000), Some(500)));
}

#[test]
#[ignore = "R5: card bills from before the card's own history are in no figure"]
fn card_bills_from_before_the_cards_history_count_as_spending() {
    let mut database = database();
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    for month in 1..=6 {
        push(&mut database, tx(GIRO, "Bank", "Kreditkartenabrechnung", -80_000, date(2026, month, 1)));
        // The bank gave the card's purchases from May on.
        if month >= 5 {
            push(&mut database, tx(card, "Zalando SE", "", -80_000, date(2026, month, 10)));
        }
    }
    let analysis = Analysis::build(&database, date(2026, 6, 20));

    let spending: Vec<Money> =
        analysis.trend(ReportScope::All, usize::MAX).unwrap().iter().map(|point| point.spending).collect();

    assert_eq!(spending, [eur(80_000); 6], "the bill where the purchases are missing");
}

#[test]
#[ignore = "R5: a card bill without its other side is missing from the account that paid it"]
fn a_card_bill_leaves_the_account_that_paid_it() {
    let mut database = database();
    database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(GIRO, "Bank", "Kreditkartenabrechnung", -80_000, date(2026, 2, 5)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let giro = report(&analysis, ReportScope::Account(GIRO), 0);

    assert_eq!(giro.left_over, eur(-80_000), "how the balance changed");
}

#[test]
#[ignore = "R5: trends and their averages count periods before the account's first transaction"]
fn a_trend_starts_with_the_accounts_own_history() {
    let mut database = salaried(1, &[]);
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    for month in 9..=12 {
        push(&mut database, tx(card, "Zalando SE", "", -20_000, date(2026, month, 10)));
    }
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let scope = ReportScope::Account(card);
    let shopping = key(&database, BuiltinCategory::Shopping);

    let first = analysis.trend(scope, usize::MAX).unwrap()[0].period_index;
    let first_of_category = analysis.category_trend(scope, shopping, usize::MAX).unwrap()[0].period_index;

    let history = analysis.period_containing(scope, date(2026, 9, 10)).unwrap();
    assert_eq!((first, first_of_category), (history, history));
}
