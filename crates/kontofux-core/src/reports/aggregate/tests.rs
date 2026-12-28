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
    push(&mut database, tx(GIRO, "Fondsbank", "ETF-Sparplan", -50_000, day(5)));
    let out = Transaction { counterparty_iban: Some(SAVINGS_IBAN.to_string()), ..tx(GIRO, "Me", "", -20_000, day(6)) };
    push(&mut database, out);
    let back = Transaction { counterparty_iban: Some(GIRO_IBAN.to_string()), ..tx(SAVINGS, "Me", "", 20_000, day(6)) };
    push(&mut database, back);
    push(&mut database, tx(GIRO, "Some Person", "Danke", -3_000, day(7)));
    push(&mut database, tx(GIRO, "Oma", "Geburtstag", 1_000, day(8)));
    database
}

#[test]
fn income_and_spending_are_real_and_money_moved_is_neither() {
    let database = february();
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let groceries = key(&database, BuiltinCategory::Groceries);
    let supermarket = key(&database, BuiltinCategory::Supermarket);
    let income = key(&database, BuiltinCategory::Income);
    let savings = key(&database, BuiltinCategory::SavingsInvestments);

    let report = report(&analysis, ReportScope::All, analysis.current_period(ReportScope::All));

    assert!(report.is_current);
    assert_eq!(report.currency, Currency::EUR);
    assert_eq!(report.income, eur(301_000), "salary and uncategorised money in");
    assert_eq!(report.spending, eur(11_000), "groceries less the refund, and uncategorised money out");
    assert_eq!(report.refunds, eur(2_000));
    assert_eq!((report.moved_in, report.moved_out), (eur(0), eur(50_000)), "the transfer cancels out");
    assert_eq!(report.left_over, eur(240_000), "how the balance changed");
    assert_eq!(report.saved, eur(290_000));
    assert_eq!(report.savings_rate_permille, Some(963));
    assert_eq!(report.uncategorised_count, 2);
    assert_eq!(report.transaction_count, 6);
    assert_eq!((report.usual, report.complete_before), (None, 0));

    let spending = &report.spending_by_category;
    let kinds: Vec<LineKind> = spending.iter().map(|line| line.kind).collect();
    assert_eq!(kinds, [LineKind::Category(groceries), LineKind::Uncategorised]);
    assert_eq!((spending[0].amount, spending[0].count, spending[0].share_permille), (eur(8_000), 2, Some(727)));
    assert_eq!(
        (spending[0].children[0].kind, spending[0].children[0].amount),
        (LineKind::Category(supermarket), eur(8_000))
    );
    assert_eq!(spending[1].amount, eur(3_000));
    let kinds: Vec<LineKind> = report.income_by_category.iter().map(|line| line.kind).collect();
    assert_eq!(kinds, [LineKind::Category(income), LineKind::Uncategorised]);
    let moved = &report.moved_out_by_account;
    assert_eq!((moved.len(), moved[0].kind, moved[0].amount), (1, LineKind::Savings, eur(50_000)));
    assert_eq!(moved[0].children[0].kind, LineKind::Category(savings));
    assert!(report.moved_in_by_account.is_empty());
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

    let refunded = report(&analysis, ReportScope::Account(GIRO), index);

    assert_eq!(refunded.spending, eur(0), "never below zero");
    assert_eq!(refunded.income, eur(370_000), "what came back beyond the spending is money in");
    assert_eq!(refunded.left_over, eur(370_000), "the balance change");
    assert_eq!(refunded.refunds, eur(90_000));
    assert_eq!(refunded.savings_rate_permille, Some(1_000));
    let line = refunded.income_by_category.iter().find(|l| l.kind == LineKind::Refunds).unwrap();
    assert_eq!((line.amount, line.children[0].kind), (eur(70_000), LineKind::Category(shopping)));
    assert!(refunded.spending_by_category.is_empty());

    let back = Selection::Category { id: shopping, direction: Some(Direction::In) };
    assert_eq!(analysis.drill_down(ReportScope::All, index, back).len(), 1, "the refund, under its category");
    assert_eq!(analysis.drill_down(ReportScope::All, index, Selection::Refunds).len(), 2, "what the line is made of");
    let both = Selection::Category { id: shopping, direction: None };
    assert_eq!(analysis.drill_down(ReportScope::All, index, both).len(), 2);

    // Spending in another category stays: refunds are netted per category.
    push(&mut database, tx(GIRO, "REWE Markt", "", -100_000, day(6)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));
    let report = report(&analysis, ReportScope::Account(GIRO), index);
    assert_eq!((report.income, report.spending), (eur(370_000), eur(100_000)));
    let amounts: Vec<(LineKind, i64)> =
        report.spending_by_category.iter().map(|line| (line.kind, line.amount.minor())).collect();
    let groceries = LineKind::Category(key(&database, BuiltinCategory::Groceries));
    assert_eq!(amounts, [(groceries, 100_000)]);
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

    let all = report(&analysis, ReportScope::All, index);
    let giro = report(&analysis, ReportScope::Account(GIRO), index);
    assert_eq!((giro.moved_out, giro.moved_in), (eur(70_000), eur(5_000)), "the savings plan and the savings account");
    assert_eq!((giro.income, giro.spending), (all.income, all.spending), "the same as with all accounts");
    let left_over: i64 = database.transactions.iter().filter(|t| t.account_id == GIRO).map(|t| t.amount.minor()).sum();
    assert_eq!(giro.left_over, eur(left_over), "the balance change");
    assert_eq!((giro.saved, giro.savings_rate_permille), (eur(290_000), Some(963)));
    let to_savings = &giro.moved_out_by_account[0];
    assert_eq!((to_savings.kind, to_savings.amount), (LineKind::Savings, eur(70_000)));
    assert!(to_savings
        .children
        .iter()
        .any(|c| c.kind == LineKind::Account(savings_account) && c.amount == eur(20_000)));
    let from_savings = &giro.moved_in_by_account[0];
    assert_eq!((from_savings.kind, from_savings.amount), (LineKind::Savings, eur(5_000)));
    let out = Selection::Account { account: savings_account, direction: Direction::Out };
    assert_eq!(analysis.drill_down(ReportScope::Account(GIRO), index, out).len(), 1);
    assert_eq!(analysis.drill_down(ReportScope::Account(GIRO), index, Selection::Savings(Direction::In)).len(), 1);

    let savings = report(&analysis, ReportScope::Account(SAVINGS), index);
    assert_eq!((savings.income, savings.spending), (eur(0), eur(0)));
    assert_eq!((savings.moved_in, savings.moved_out), (eur(20_000), eur(5_000)));
    assert_eq!(savings.savings_rate_permille, None, "no income");
    let from = savings.moved_in_by_account.iter().map(|l| l.kind).collect::<Vec<_>>();
    assert_eq!(from, [LineKind::OtherAccounts], "a checking account isn't savings");

    assert_eq!((all.moved_in, all.moved_out), (eur(0), eur(50_000)), "only the savings plan leaves Kontofux");
    assert!(analysis.drill_down(ReportScope::All, index, out).is_empty());
}

#[test]
fn excluded_categories_are_neither_income_nor_spending_and_pending_entries_count() {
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

    assert_eq!(report.spending, eur(11_500));
    assert_eq!((report.moved_out, report.left_over), (eur(90_000), eur(199_500)), "but it left the account");
    assert_eq!(report.moved_out_by_account[1].kind, LineKind::OtherAccounts);
    assert_eq!(report.pending_count, 1);
    assert_eq!(report.transaction_count, 8);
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
    assert_eq!(report.spending, eur(11_000));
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
fn usual_amounts_need_three_complete_previous_periods() {
    let database = four_months(1);
    let analysis = Analysis::build(&database, date(2026, 3, 20));
    let groceries = key(&database, BuiltinCategory::Groceries);
    assert_eq!(analysis.periods(ReportScope::All).len(), 4);

    let february = report(&analysis, ReportScope::All, 2);
    assert_eq!((february.usual, february.complete_before), (None, 2));
    assert_eq!(february.spending_by_category[0].average, None);

    let march = report(&analysis, ReportScope::All, 3);
    let amount = |minor| UsualAmount { amount: eur(minor), periods: 3, since_change: false };
    assert_eq!(
        march.usual,
        Some(Usual { income: amount(300_000), spending: amount(7_000), left_over: amount(293_000), moved: amount(0) }),
        "the middle of 12,000, 7,000 and 7,000"
    );
    assert_eq!(analysis.usual(ReportScope::All).unwrap(), march.usual);
    assert_eq!(march.usual.unwrap().savings_rate_permille(), Some(977));
    // A category has its mean, which counts periods without any.
    let line = &march.spending_by_category[0];
    assert_eq!(line.kind, LineKind::Category(groceries));
    let average = Average { amount: eur(8_667), periods: 3 };
    assert_eq!((line.average, line.children[0].average), (Some(average), Some(average)), "26,000 / 3 rounded");

    // A first month that starts before the earliest transaction is
    // incomplete and doesn't count.
    let partial = report(&Analysis::build(&four_months(5), date(2026, 3, 20)), ReportScope::All, 3);
    assert_eq!((partial.usual, partial.complete_before), (None, 2));
}

#[test]
fn an_account_with_a_shorter_history_has_no_empty_periods_in_its_averages() {
    let mut database = four_months(1);
    // The card's bank gave transactions from 1 January only.
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    for (day, minor) in
        [(date(2026, 1, 1), -4_000), (date(2026, 2, 9), -2_000), (date(2026, 3, 4), -3_000), (date(2026, 4, 4), -1_000)]
    {
        push(&mut database, tx(card, "Zalando", "", minor, day));
    }
    let analysis = Analysis::build(&database, date(2026, 4, 20));
    let scope = ReportScope::Account(card);
    let shopping = key(&database, BuiltinCategory::Shopping);

    let april = report(&analysis, scope, 4);
    let usual = april.usual.unwrap().spending;
    assert_eq!((usual.periods, usual.amount), (3, eur(3_000)), "January to March, not an empty December");
    assert_eq!(april.pace.unwrap().typical_by_this_day, eur(3_000));
    assert_eq!(april.spending_by_category[0].average, Some(Average { amount: eur(3_000), periods: 3 }));
    assert_eq!(analysis.budget_suggestion(scope, shopping).unwrap().unwrap().periods, 3);

    // All accounts: from the earliest transaction of any.
    assert_eq!(report(&analysis, ReportScope::All, 4).complete_before, 4);
    let bank = database.account_groups[0].id;
    assert_eq!(report(&analysis, ReportScope::Group(bank), 4).complete_before, 4);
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
    assert_eq!((trend[0].complete, trend[1].complete), (true, false), "the current one isn't over");
    assert_eq!(trend[1].savings_rate_permille, None);
    assert_eq!(analysis.trend(ReportScope::All, usize::MAX).unwrap().len(), 4);
    assert!(analysis.trend(ReportScope::All, 0).unwrap().is_empty());

    let expected =
        [(0, eur(12_000)), (1, eur(7_000)), (2, eur(7_000)), (3, eur(1_200))].map(|(period_index, amount)| {
            CategoryTrendPoint { period_index, complete: period_index < 3, amount, budget: None }
        });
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
        for point in analysis.trend(scope, usize::MAX).unwrap() {
            let index = point.period_index;
            let r = report(&analysis, scope, index);
            let sum = |lines: &[CategoryLine]| lines.iter().map(|l| l.amount.minor()).sum::<i64>();
            assert_eq!(sum(&r.spending_by_category), r.spending.minor(), "{scope:?} {index}");
            assert_eq!(sum(&r.income_by_category), r.income.minor(), "{scope:?} {index}");
            assert_eq!(sum(&r.moved_in_by_account), r.moved_in.minor(), "{scope:?} {index}");
            assert_eq!(sum(&r.moved_out_by_account), r.moved_out.minor(), "{scope:?} {index}");
            let lines = || {
                let lists =
                    [&r.spending_by_category, &r.income_by_category, &r.moved_in_by_account, &r.moved_out_by_account];
                lists.into_iter().flatten()
            };
            for line in lines() {
                let children: usize = line.children.iter().map(|c| c.count).sum();
                assert!(children <= line.count && line.children.iter().all(|c| c.children.is_empty()));
            }
            assert_eq!((point.income, point.spending, point.left_over), (r.income, r.spending, r.left_over));
            assert_eq!((point.saved, point.savings_rate_permille), (r.saved, r.savings_rate_permille));
            let uncategorised = lines().filter(|l| l.kind == LineKind::Uncategorised);
            assert_eq!(uncategorised.map(|l| l.count).sum::<usize>(), r.uncategorised_count);
            assert_eq!(lines().map(|l| l.count).sum::<usize>(), r.transaction_count);
        }
    }
    let february = report(&analysis, ReportScope::All, 2);
    let refunds = february.income_by_category.iter().find(|l| l.kind == LineKind::Refunds).unwrap();
    assert_eq!(refunds.amount, eur(10_000), "Zalando's, less what was bought there");
    assert_eq!(february.refunds, eur(14_000), "Zalando's and REWE's");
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
    assert!(report.spending_by_category.is_empty() && report.pace.is_none() && report.usual.is_none());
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
            earlier: vec![],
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
    let forecast = analysis.outlook(ReportScope::All).unwrap().expect("a checking account");
    let _ = analysis.outlook(ReportScope::Account(SAVINGS)).unwrap();
    let _ = analysis.account_outlooks(ReportScope::All).unwrap();
    let _ = analysis.trend(ReportScope::Group(bank), usize::MAX).unwrap();
    let elapsed = started.elapsed();

    assert!(recurring.series.iter().any(|s| s.name == "ACME GmbH" && s.salary), "{:?}", recurring.series.len());
    assert!(forecast.everyday_from.is_some());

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
    let forecast = analysis.outlook(scope).unwrap().expect("a credit card");
    assert_eq!(forecast.periods[0].end, period.end, "until the next salary");
    assert_eq!(analysis.trend(scope, usize::MAX).unwrap()[0].period_index, index - 1, "since its first purchase");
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

    let to_savings = giro.moved_out_by_account.iter().find(|line| line.kind == LineKind::Savings).unwrap();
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
            assert_eq!((point.income, point.saved), (eur(360_000), eur(150_000)), "{scope:?} {point:?}");
        }
    }
    let giro = report(&analysis, ReportScope::Account(GIRO), 10);
    assert_eq!(giro.usual.unwrap().income.periods, 10);
    assert_eq!(report(&analysis, ReportScope::All, 10).usual.unwrap().income.amount, eur(360_000));
}

#[test]
fn money_passing_through_an_account_is_no_average_income_or_spending() {
    // Three times in half a year, or once in a short history.
    let half_year = salaried(1, &[date(2026, 7, 10), date(2026, 9, 10), date(2026, 11, 10)]);
    let short = salaried(8, &[date(2026, 11, 10)]);
    for (database, periods) in [(half_year, 10), (short, 3)] {
        let analysis = Analysis::build(&database, MID_DECEMBER);
        let scope = ReportScope::Account(GIRO);

        let usual = report(&analysis, scope, analysis.current_period(scope)).usual.unwrap();

        assert_eq!(usual.income.periods, periods);
        assert_eq!((usual.income.amount, usual.spending.amount), (eur(360_000), eur(210_000)), "{periods} periods");
    }
}

#[test]
fn securities_trades_the_depot_has_no_entry_for_are_moved_not_earned_or_spent() {
    let mut database = database();
    database.add_account("Bank", "Depot".to_string(), AccountType::Depot, eur(0));
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "Depotbank", "Wertpapierabrechnung Verkauf IE00B4L5Y983", 1_500_000, day(5)));
    push(&mut database, tx(GIRO, "Depotbank", "Wertpapierabrechnung Kauf LU0290358497", -1_500_000, day(6)));
    let analysis = Analysis::build(&database, day(20));

    let giro = report(&analysis, ReportScope::Account(GIRO), 0);
    assert_eq!((giro.income, giro.spending), (eur(0), eur(0)));
    assert_eq!((giro.moved_in, giro.moved_out), (eur(1_500_000), eur(1_500_000)));
    assert!(giro.moved_in_by_account.iter().all(|line| line.kind == LineKind::Savings));
    // With the depot in the selection it never left.
    let all = report(&analysis, ReportScope::All, 0);
    assert_eq!((all.income, all.spending, all.moved_in, all.moved_out), (eur(0), eur(0), eur(0), eur(0)));
}

#[test]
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
    assert_eq!((point.income, point.savings_rate_permille), (eur(300_000), Some(500)));
}

#[test]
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
fn a_card_bill_leaves_the_account_that_paid_it() {
    let mut database = database();
    database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(GIRO, "Bank", "Kreditkartenabrechnung", -80_000, date(2026, 2, 5)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let giro = report(&analysis, ReportScope::Account(GIRO), 0);

    assert_eq!(giro.left_over, eur(-80_000), "how the balance changed");
}

#[test]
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

#[test]
fn a_card_bill_is_for_a_card_that_never_books_its_payments() {
    let mut database = database();
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(card, "Zalando SE", "", -80_000, date(2026, 2, 2)));
    push(&mut database, tx(GIRO, "Bank", "Kreditkartenabrechnung", -80_000, date(2026, 2, 25)));
    let analysis = Analysis::build(&database, date(2026, 2, 27));

    let giro = report(&analysis, ReportScope::Account(GIRO), 0);
    assert_eq!((giro.spending, giro.moved_out, giro.left_over), (eur(0), eur(80_000), eur(-80_000)));
    assert_eq!(giro.moved_out_by_account[0].children[0].kind, LineKind::Account(TransferCounterpart::Account(card)));
    let all = report(&analysis, ReportScope::All, 0);
    assert_eq!(
        (all.spending, all.moved_out, all.left_over),
        (eur(80_000), eur(0), eur(-80_000)),
        "the purchases, once"
    );
}

#[test]
fn the_users_category_wins_over_the_text_of_a_securities_trade() {
    let mut database = database();
    database.add_account("Bank", "Depot".to_string(), AccountType::Depot, eur(0));
    let course = tx(GIRO, "Akademie", "Wertpapierkauf IE00B4L5Y983 Seminar", -20_000, date(2026, 2, 5));
    let id = push(&mut database, course);
    let build = |database: &Database| Analysis::build(database, date(2026, 2, 20));
    let found = build(&database).assignment(id).unwrap();
    assert_eq!(found.source, crate::reports::AssignmentSource::SecuritiesTrade);

    let education = key(&database, BuiltinCategory::Education);
    database.transactions.make_mut(0).category_id = Some(education);
    assert_eq!(report(&build(&database), ReportScope::All, 0).spending, eur(20_000));

    database.transactions.make_mut(0).category_id = None;
    database.transactions.make_mut(0).transfer = Some(crate::reports::TransferMark::NotTransfer);
    assert_eq!(report(&build(&database), ReportScope::All, 0).spending, eur(20_000));
}

/// Salary periods from the last banking day of January 2025 to 17 December
/// 2026 (`salaried` without moves, a year longer).
fn two_years() -> Database {
    let mut database = salaried(1, &[]);
    let rule = crate::reports::PayDay::DayOfMonth { day: 31, shift: crate::reports::Shift::Earlier };
    let to = |iban: &str, tx: Transaction| Transaction { counterparty_iban: Some(iban.to_string()), ..tx };
    for day in (1..=12).map(|month| rule.date_in(2025, month)) {
        push(&mut database, to(&iban(900), tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day)));
        push(&mut database, to(&iban(901), tx(GIRO, "Kim Partner", "Anteil Miete", 60_000, day.add_days(3))));
        push(&mut database, to(&iban(902), tx(GIRO, "Hausverwaltung", "Miete", -120_000, day.add_days(4))));
        for week in 1..=3 {
            push(&mut database, tx(GIRO, "REWE Markt", "", -30_000, day.add_days(5 * week)));
        }
    }
    database
}

#[test]
fn a_yearly_payment_counts_with_its_share_before_and_after_it_is_paid() {
    let mut database = two_years();
    for year in [2025, 2026] {
        let insurance = Transaction {
            creditor_id: Some("DE98ZZZ09999999999".to_string()),
            mandate_reference: Some("KFZ-4711".to_string()),
            ..tx(GIRO, "HUK-COBURG", "Beitrag", -90_000, date(year, 10, 5))
        };
        push(&mut database, insurance);
    }
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let scope = ReportScope::Account(GIRO);

    for index in [analysis.current_period(scope), analysis.current_period(scope) - 5] {
        let usual = report(&analysis, scope, index).usual.unwrap();
        assert_eq!(usual.spending.amount, eur(210_000 + 7_500), "rent, food and a twelfth of 900");
        assert_eq!(usual.income.amount, eur(360_000));
    }
    let paid = report(&analysis, scope, analysis.period_containing(scope, date(2026, 10, 5)).unwrap());
    assert_eq!(paid.spending, eur(300_000), "the period it is paid in has it in full");
}

#[test]
fn a_payment_every_two_months_counts_with_half_of_it_not_on_top_of_it() {
    let mut database = salaried(1, &[]);
    for month in [1, 3, 5, 7, 9, 11] {
        let fee = Transaction {
            creditor_id: Some("DE98ZZZ09999999999".to_string()),
            mandate_reference: Some("ABFALL-1".to_string()),
            ..tx(GIRO, "Stadtreinigung", "", -6_000, date(2026, month, 5))
        };
        push(&mut database, fee);
    }

    let usual = Analysis::build(&database, MID_DECEMBER).usual(ReportScope::All).unwrap().unwrap();

    assert_eq!(usual.spending.amount, eur(210_000 + 3_000));
}

#[test]
fn a_pay_rise_is_usual_from_the_third_salary_on_and_a_bonus_never_is() {
    let mut database = salaried(1, &[]);
    let salaries: Vec<usize> =
        (0..database.transactions.len()).filter(|&i| database.transactions[i].counterparty == "ACME GmbH").collect();
    // A bonus in the June period, 300 more from the September salary on.
    let bonus = tx(GIRO, "ACME GmbH", "Bonus", 800_000, date(2026, 6, 15));
    push(&mut database, Transaction { counterparty_iban: Some(iban(900)), ..bonus });
    for &index in &salaries[8..] {
        database.transactions.make_mut(index).amount = eur(330_000);
    }
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let usual = |index| report(&analysis, ReportScope::All, index).usual.unwrap().income;

    assert_eq!(analysis.periods(ReportScope::All).len(), 11);
    for index in 3..10 {
        assert_eq!(usual(index).amount, eur(360_000), "{index}");
    }
    // September and October are over; November is the third.
    let later = Analysis::build(&database, date(2027, 1, 20));
    let later = later.usual(ReportScope::All).unwrap().unwrap().income;
    assert_eq!((later.amount, later.periods, later.since_change), (eur(390_000), 3, true));
}

#[test]
fn periods_missing_from_the_history_are_in_no_figure_but_the_trend() {
    let mut database = salaried(1, &[]);
    // A file until March, a sync from October on.
    let gap = date(2026, 3, 31)..date(2026, 9, 30);
    let kept: Vec<Transaction> =
        database.transactions.iter().filter(|tx| !gap.contains(&tx.booking_date)).cloned().collect();
    database.transactions = kept.into_iter().collect();
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    // A second checking account used once in a while has no gaps.
    let second = database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(0));
    for month in [2, 8] {
        push(&mut database, tx(second, "Verein", "", -1_000, date(2026, month, 3)));
    }
    let analysis = Analysis::build(&database, MID_DECEMBER);

    let trend = analysis.trend(ReportScope::All, usize::MAX).unwrap();
    let complete: Vec<u32> = trend
        .iter()
        .filter(|point| point.complete)
        .map(|point| analysis.periods(ReportScope::All)[point.period_index].start.month())
        .collect();
    assert_eq!(complete, [2, 10, 11], "April to August are missing, March and September are at its edges");
    let usual = analysis.usual(ReportScope::All).unwrap().unwrap();
    assert_eq!((usual.income.periods, usual.income.amount), (3, eur(360_000)));
}

/// A year with everything that once was wrong: a card with a shorter
/// history than its bills, a depot with linked and unlinked trades, money
/// passing through, a household account in its own group, refunds, a
/// salary taken back, an excluded category, pending entries and one dated
/// ahead, and a group of a savings account with the depot it pays for.
struct Year {
    database: Database,
    card: u64,
    household: u64,
    /// The depots with the payments that name them.
    depots: [(u64, Vec<u64>); 2],
    /// Proceeds of sales in one of the depots, by their text only.
    by_text: Vec<u64>,
    /// A card that books no payments of its own, and its bills.
    silent: (u64, Vec<u64>),
}

fn realistic_year() -> Year {
    let mut database = salaried(1, &[date(2026, 7, 10), date(2026, 11, 10)]);
    let to = |iban: &str, tx: Transaction| Transaction { counterparty_iban: Some(iban.to_string()), ..tx };
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    let household = database.add_account("Home", "Household".to_string(), AccountType::Checking, eur(0));
    let depot = database.add_account("Bank", "Depot".to_string(), AccountType::Depot, eur(0));
    database.account_mut(household).unwrap().iban = Some(iban(7));
    for day in salary_days(1, 11) {
        push(&mut database, to(&iban(7), tx(GIRO, "Me", "", -70_000, day.add_days(1))));
        push(&mut database, to(GIRO_IBAN, tx(household, "Me", "", 70_000, day.add_days(1))));
        push(&mut database, tx(household, "Stadtwerke", "Strom", -65_000, day.add_days(8)));
        push(&mut database, tx(GIRO, "Bank", "Visa Kreditkartenabrechnung", -40_000, day.add_days(10)));
        // The card's bank gave its history from June on.
        if day >= date(2026, 6, 1) {
            push(&mut database, tx(card, "Zalando SE", "Bestellung", -50_000, day.add_days(6)));
            push(&mut database, tx(card, "Zalando SE", "Retoure", 10_000, day.add_days(9)));
            push(&mut database, tx(card, "Bank", "Kreditkartenabrechnung", 40_000, day.add_days(10)));
        }
    }
    let salary = key(&database, BuiltinCategory::Salary);
    let uncounted = key(&database, BuiltinCategory::Transfers);
    let taken_back = tx(GIRO, "ACME GmbH", "Storno Gehalt", -300_000, date(2026, 5, 4));
    push(&mut database, Transaction { category_id: Some(salary), ..taken_back });
    push(&mut database, to(&iban(900), tx(GIRO, "ACME GmbH", "Korrektur Gehalt", 300_000, date(2026, 5, 5))));
    push(
        &mut database,
        Transaction { category_id: Some(uncounted), ..tx(GIRO, "Kasse", "", -5_000, date(2026, 8, 4)) },
    );
    push(&mut database, tx(GIRO, "Finanzamt", "Erstattung", 45_000, date(2026, 8, 12)));
    push(&mut database, tx(GIRO, "Booking.com", "Urlaub", -310_000, date(2026, 8, 13)));
    let sale = push(
        &mut database,
        tx(GIRO, "Depotbank", "Wertpapierabrechnung Verkauf IE00B4L5Y983", 500_000, date(2026, 4, 14)),
    );
    let linked = push(&mut database, to(&iban(8), tx(GIRO, "Broker", "Kauf", -120_000, date(2026, 9, 14))));
    database.account_mut(depot).unwrap().iban = Some(iban(8));
    let pending = |tx| Transaction { status: BookingStatus::Pending, ..tx };
    push(&mut database, pending(tx(GIRO, "Shell", "", -6_000, date(2026, 12, 18))));
    // The retirement provision: a savings account and the depot it pays
    // for, fed from the checking account.
    let provision = database.add_account("Retirement", "Provision".to_string(), AccountType::Savings, eur(0));
    let fund = database.add_account("Retirement", "Fund".to_string(), AccountType::Depot, eur(0));
    database.account_mut(provision).unwrap().iban = Some(iban(9));
    database.account_mut(fund).unwrap().iban = Some(iban(10));
    let mut into_fund = Vec::new();
    for day in salary_days(1, 11) {
        push(&mut database, to(&iban(9), tx(GIRO, "Me", "", -25_000, day.add_days(2))));
        push(&mut database, to(GIRO_IBAN, tx(provision, "Me", "", 25_000, day.add_days(2))));
        into_fund.push(push(&mut database, to(&iban(10), tx(provision, "Broker", "Kauf", -30_000, day.add_days(4)))));
    }
    push(&mut database, tx(provision, "Broker", "Dividende DE0005140008", 4_000, date(2026, 5, 20)));
    push(&mut database, tx(provision, "Bank", "Habenzinsen", 1_200, date(2026, 10, 20)));
    let by_text = push(
        &mut database,
        tx(provision, "Broker", "Wertpapierabrechnung Verkauf IE00B4L5Y983", 7_000, date(2026, 6, 9)),
    );
    // A second card whose bank gives only its purchases, 800 a month, and
    // its bill of 800 from the checking account.
    let silent = database.add_account("Cards", "Mastercard".to_string(), AccountType::CreditCard, eur(0));
    let mut silent_bills = Vec::new();
    for day in salary_days(1, 11) {
        push(&mut database, tx(silent, "Lufthansa", "Flug", -80_000, day.add_days(3)));
        silent_bills.push(push(&mut database, tx(GIRO, "Bank", "Mastercard Abrechnung", -80_000, day.add_days(12))));
    }
    Year {
        database,
        card,
        household,
        depots: [(depot, vec![linked]), (fund, into_fund)],
        by_text: vec![sale, by_text],
        silent: (silent, silent_bills),
    }
}

#[test]
fn over_a_year_every_figure_agrees_with_the_balance_and_with_each_other() {
    let Year { mut database, card, household, depots, by_text, silent } = realistic_year();
    let usd = Currency::new("USD").unwrap();
    push(
        &mut database,
        Transaction { amount: Money::from_minor(-900, usd), ..tx(GIRO, "Shop", "", 0, date(2026, 6, 3)) },
    );
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let groups = database.account_groups.iter().map(|group| ReportScope::Group(group.id));
    let retirement = database.account_groups.iter().find(|group| group.name == "Retirement").unwrap().clone();
    let accounts = [GIRO, SAVINGS, card, silent.0, household, retirement.accounts[0].id].map(ReportScope::Account);
    let in_scope = |scope, account: u64| match scope {
        ReportScope::All => true,
        ReportScope::Group(id) => database.group_of(account).map(|group| group.id) == Some(id),
        ReportScope::Account(id) => account == id,
    };

    for scope in [ReportScope::All].into_iter().chain(groups).chain(accounts) {
        let mut checked = 0;
        for point in analysis.trend(scope, usize::MAX).unwrap() {
            let index = point.period_index;
            let r = report(&analysis, scope, index);
            let at = format!("{scope:?} {}", r.period.start);
            // The balance, from the transactions themselves.
            let balance: i64 = database
                .transactions
                .iter()
                .filter(|tx| in_scope(scope, tx.account_id) && r.period.contains(tx.booking_date))
                .filter(|tx| tx.amount.currency() == Currency::EUR)
                // What the group put into its own depots is still there.
                .filter(|tx| !depots.iter().any(|(depot, paid)| in_scope(scope, *depot) && paid.contains(&tx.id)))
                // Which depot a text means may be open: both could be it.
                .filter(|tx| !by_text.contains(&tx.id) || !depots.iter().all(|(depot, _)| in_scope(scope, *depot)))
                // A card that books no payments: its balance rises by the
                // bill, which is in no transaction of its own.
                .filter(|tx| !(in_scope(scope, silent.0) && silent.1.contains(&tx.id)))
                .map(|tx| tx.amount.minor())
                .sum();
            assert_eq!(r.left_over, eur(balance), "{at}: the balance change");
            let sum = r.income.minor() - r.spending.minor() + r.moved_in.minor() - r.moved_out.minor();
            assert_eq!(sum, balance, "{at}: income - spending + moved");
            assert!(!r.spending.is_negative(), "{at}");

            assert_eq!((point.income, point.spending, point.left_over), (r.income, r.spending, r.left_over), "{at}");
            let total = |lines: &[CategoryLine]| lines.iter().map(|line| line.amount.minor()).sum::<i64>();
            assert_eq!(total(&r.income_by_category), r.income.minor(), "{at}");
            assert_eq!(total(&r.spending_by_category), r.spending.minor(), "{at}");
            assert_eq!(total(&r.moved_in_by_account), r.moved_in.minor(), "{at}");
            assert_eq!(total(&r.moved_out_by_account), r.moved_out.minor(), "{at}");
            for (lines, sign) in [(&r.income_by_category, 1), (&r.spending_by_category, -1)] {
                for line in lines {
                    let LineKind::Category(id) = line.kind else { continue };
                    let trend = analysis.category_trend(scope, id, usize::MAX).unwrap();
                    let in_trend = trend.iter().find(|point| point.period_index == index).unwrap();
                    assert_eq!(in_trend.amount, line.amount, "{at}: the category's trend");
                    let shown = analysis.drill_down(scope, index, Selection::Category { id, direction: None });
                    let amounts = shown.iter().map(|&id| database.transaction(id).unwrap().amount.minor());
                    assert_eq!((shown.len(), amounts.sum::<i64>() * sign), (line.count, line.amount.minor()), "{at}");
                    if let (Some(average), true) = (line.average, index == analysis.current_period(scope)) {
                        let complete: Vec<i64> =
                            trend.iter().filter(|p| p.complete).map(|p| p.amount.minor()).collect();
                        let mean = div_round(complete.iter().map(|&a| i128::from(a)).sum(), complete.len() as i128);
                        assert_eq!(i128::from(average.amount.minor()), mean, "{at}: the trend's average");
                    }
                }
            }
            checked += 1;
        }
        assert!(checked >= 6 || checked == 1, "{scope:?}: {checked}");
    }

    // And they are what this household would say.
    let usual = analysis.usual(ReportScope::All).unwrap().unwrap();
    assert_eq!(usual.income.amount, eur(360_000));
    assert_eq!(usual.spending.amount, eur(120_000 + 90_000 + 65_000 + 40_000 + 80_000), "the second card's once");
    let home = analysis.usual(ReportScope::Account(household)).unwrap().unwrap();
    assert_eq!((home.income.amount, home.spending.amount, home.left_over.amount), (eur(0), eur(65_000), eur(5_000)));
    let provision = analysis.usual(ReportScope::Group(retirement.id)).unwrap().unwrap();
    assert_eq!((provision.spending.amount, provision.left_over.amount), (eur(0), eur(25_000)), "paid in, still there");
}

/// A group "Retirement" with a savings account and a depot, and a checking
/// account elsewhere. Returns the group, the savings account and the depot.
fn retirement() -> (Database, ReportScope, u64, u64) {
    let mut database = database();
    let savings = database.add_account("Retirement", "Provision".to_string(), AccountType::Savings, eur(0));
    let depot = database.add_account("Retirement", "Fund".to_string(), AccountType::Depot, eur(0));
    database.account_mut(savings).unwrap().iban = Some(iban(9));
    let group = ReportScope::Group(database.group_of(depot).unwrap().id);
    (database, group, savings, depot)
}

#[test]
fn a_group_buying_securities_from_its_own_account_neither_spends_nor_moves_money() {
    let (mut database, group, savings, depot) = retirement();
    let day = |d| date(2026, 2, d);
    let fed = Transaction { counterparty_iban: Some(GIRO_IBAN.into()), ..tx(savings, "Me", "", 10_000, day(1)) };
    push(&mut database, fed);
    push(&mut database, tx(savings, "Broker", "Wertpapierabrechnung Kauf IE00B4L5Y983", -90_000, day(3)));
    push(&mut database, tx(savings, "Broker", "Dividende IE00B4L5Y983", 1_500, day(4)));
    push(&mut database, tx(savings, "Bank", "Habenzinsen", 500, day(5)));
    push(&mut database, tx(savings, "Bank", "Kontoführung", -100, day(6)));
    let analysis = Analysis::build(&database, day(20));

    let all = report(&analysis, group, 0);
    assert_eq!((all.income, all.spending), (eur(2_000), eur(100)), "dividend and interest stay income");
    assert_eq!((all.moved_in, all.moved_out), (eur(10_000), eur(0)), "only what was paid in");
    assert_eq!(all.left_over, eur(11_900), "78,100 less on the account, 90,000 more in the depot");
    assert_eq!(all.overspent(), None);

    let alone = report(&analysis, ReportScope::Account(savings), 0);
    assert_eq!((alone.income, alone.spending, alone.moved_out), (eur(2_000), eur(100), eur(90_000)));
    assert_eq!((alone.left_over, alone.overspent()), (eur(-78_100), None), "buying securities is no overspending");
    assert_eq!(report(&analysis, ReportScope::Account(depot), 0).transaction_count, 0);
}

#[test]
fn a_trade_that_may_be_with_a_depot_outside_the_group_is_moved_money() {
    let (mut database, group, savings, depot) = retirement();
    push(&mut database, tx(savings, "Broker", "Wertpapierkauf IE00B4L5Y983", -90_000, date(2026, 2, 3)));
    let moved_out =
        |database: &Database, scope| report(&Analysis::build(database, date(2026, 2, 20)), scope, 0).moved_out;
    assert_eq!(moved_out(&database, group), eur(0), "there is only this depot");

    // Nothing says which of two depots it was.
    let other = database.add_account("Broker", "Trading".to_string(), AccountType::Depot, eur(0));
    assert_eq!(moved_out(&database, group), eur(90_000));
    assert_eq!(moved_out(&database, ReportScope::All), eur(0), "either way it stays in the selection");

    // Known to be paid from this account, it is the group's.
    database.set_reference_account(depot, Some(savings)).unwrap();
    assert_eq!(moved_out(&database, group), eur(0));
    // Known to be paid from others only, neither has bought it.
    database.set_reference_account(depot, Some(GIRO)).unwrap();
    database.set_reference_account(other, Some(GIRO)).unwrap();
    assert_eq!(moved_out(&database, ReportScope::All), eur(90_000));
}

#[test]
fn the_usual_figures_agree_with_each_other_after_a_fall_with_a_refund() {
    // Pay 3,000, from January part time 1,800; a tax refund in February.
    let mut database = two_years();
    let kept: Vec<Transaction> = database.transactions.iter().filter(|tx| tx.counterparty != "Me").cloned().collect();
    database.transactions = kept.into_iter().collect();
    let salaries: Vec<usize> =
        (0..database.transactions.len()).filter(|&i| database.transactions[i].counterparty == "ACME GmbH").collect();
    for &index in &salaries {
        if database.transactions[index].booking_date >= date(2026, 1, 1) {
            database.transactions.make_mut(index).amount = eur(180_000);
        }
    }
    push(&mut database, tx(GIRO, "Finanzamt", "Steuererstattung", 220_000, date(2026, 2, 10)));
    let analysis = Analysis::build(&database, MID_DECEMBER);

    for index in 3..analysis.periods(ReportScope::Account(GIRO)).len() {
        let r = report(&analysis, ReportScope::Account(GIRO), index);
        let Some(usual) = r.usual else { continue };
        let (income, spending, left) =
            (usual.income.amount.minor(), usual.spending.amount.minor(), usual.left_over.amount.minor());
        assert_eq!(left, income - spending, "{index}: {usual:?}");
    }
}

#[test]
fn a_transfer_to_an_account_from_before_its_history_stays_visible() {
    // The household account's bank gave data from October on.
    let mut database = salaried(1, &[]);
    let household = database.add_account("Bank", "Household".to_string(), AccountType::Checking, eur(0));
    database.account_mut(household).unwrap().iban = Some(iban(7));
    let to = |iban: &str, tx: Transaction| Transaction { counterparty_iban: Some(iban.to_string()), ..tx };
    for day in salary_days(1, 11) {
        push(&mut database, to(&iban(7), tx(GIRO, "Me", "", -120_000, day.add_days(1))));
        if day >= date(2026, 9, 30) {
            push(&mut database, to(GIRO_IBAN, tx(household, "Me", "", 120_000, day.add_days(1))));
            for week in 1..=3 {
                push(&mut database, tx(household, "REWE Markt", "", -38_000, day.add_days(2 + 7 * week)));
            }
        }
    }
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let april =
        report(&analysis, ReportScope::All, analysis.period_containing(ReportScope::All, date(2026, 4, 10)).unwrap());
    assert_eq!(april.moved_out, eur(120_000), "to the household account, before its history");
    let trend = analysis.trend(ReportScope::All, usize::MAX).unwrap();
    assert!(
        trend
            .iter()
            .filter(|point| point.complete)
            .all(|point| { analysis.periods(ReportScope::All)[point.period_index].start >= date(2026, 10, 30) }),
        "a period without the household account's spending isn't whole"
    );
}

#[test]
fn a_card_paid_by_transfer_before_its_history_is_spending() {
    let mut database = database();
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    database.account_mut(card).unwrap().iban = Some(iban(5));
    let to = |tx: Transaction| Transaction { counterparty_iban: Some(iban(5)), ..tx };
    for month in 1..=6 {
        push(&mut database, to(tx(GIRO, "Bank", "Ausgleich", -80_000, date(2026, month, 1))));
        if month >= 5 {
            push(&mut database, tx(card, "Zalando SE", "", -80_000, date(2026, month, 10)));
            push(
                &mut database,
                Transaction {
                    counterparty_iban: Some(GIRO_IBAN.into()),
                    ..tx(card, "Ausgleich", "", 80_000, date(2026, month, 1))
                },
            );
        }
    }
    let analysis = Analysis::build(&database, date(2026, 6, 20));

    let spending: Vec<Money> =
        analysis.trend(ReportScope::All, usize::MAX).unwrap().iter().map(|point| point.spending).collect();

    assert_eq!(spending, [eur(80_000); 6], "the transfer where the purchases are missing");
}

#[test]
fn the_bill_of_a_card_that_isnt_in_the_selection_or_in_kontofux_stays_visible() {
    let mut database = database();
    let visa = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(visa, "Zalando SE", "", -10_000, date(2026, 2, 2)));
    push(&mut database, tx(GIRO, "American Express", "Abrechnung", -80_000, date(2026, 2, 25)));
    let analysis = Analysis::build(&database, date(2026, 2, 27));

    let all = report(&analysis, ReportScope::All, 0);
    assert_eq!((all.spending, all.left_over), (eur(90_000), eur(-90_000)), "American Express isn't in Kontofux");

    // A second card in another group: the bill may be for either.
    let mut database = database_with_two_cards();
    let analysis = Analysis::build(&database, date(2026, 2, 27));
    let bank = ReportScope::Group(database.group_of(GIRO).unwrap().id);
    let r = report(&analysis, bank, 0);
    assert_eq!((r.spending, r.moved_out), (eur(0), eur(80_000)), "moved to one of them");
    assert_eq!(report(&analysis, ReportScope::All, 0).spending, eur(30_000), "the purchases, once");
    database.transactions.make_mut(2).purpose = "Visa Abrechnung".into();
    let r = report(&Analysis::build(&database, date(2026, 2, 27)), bank, 0);
    assert_eq!(r.moved_out_by_account[0].children[0].kind, LineKind::Account(TransferCounterpart::Account(3)));
}

/// A checking account, a Visa (3) in the group "Cards" and a Mastercard
/// (4) in "Other Cards", each with purchases, and a bill without a name.
fn database_with_two_cards() -> Database {
    let mut database = database();
    let visa = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    let master = database.add_account("Other Cards", "Mastercard".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(visa, "Zalando SE", "", -10_000, date(2026, 2, 2)));
    push(&mut database, tx(master, "Thalia", "", -20_000, date(2026, 2, 3)));
    push(&mut database, tx(GIRO, "Bank", "Kreditkartenabrechnung", -80_000, date(2026, 2, 25)));
    database
}

#[test]
fn a_transfer_to_an_account_in_another_currency_is_moved_money() {
    let mut database = database();
    let usd = Currency::new("USD").unwrap();
    let dollars = database.add_account("Bank", "Dollars".to_string(), AccountType::Checking, Money::zero(usd));
    database.account_mut(dollars).unwrap().iban = Some(iban(6));
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 270_000, date(2026, 2, 1)));
    push(
        &mut database,
        Transaction { counterparty_iban: Some(iban(6)), ..tx(GIRO, "Me", "", -100_000, date(2026, 2, 3)) },
    );
    let back = tx(dollars, "Me", "", 0, date(2026, 2, 3));
    push(
        &mut database,
        Transaction { counterparty_iban: Some(GIRO_IBAN.into()), amount: Money::from_minor(108_000, usd), ..back },
    );
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let all = report(&analysis, ReportScope::All, 0);

    assert_eq!((all.moved_out, all.left_over), (eur(100_000), eur(170_000)), "the euro balance rose by 1,700");
}

#[test]
fn the_periods_at_the_edges_of_a_gap_are_not_whole() {
    let mut database = salaried(1, &[]);
    // A file until 9 March, a sync from 20 August.
    let kept: Vec<Transaction> = database
        .transactions
        .iter()
        .filter(|tx| tx.booking_date <= date(2026, 3, 9) || tx.booking_date >= date(2026, 8, 20))
        .cloned()
        .collect();
    database.transactions = kept.into_iter().collect();
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    let analysis = Analysis::build(&database, MID_DECEMBER);

    let usual = analysis.usual(ReportScope::All).unwrap().unwrap();
    assert_eq!((usual.income.amount, usual.spending.amount), (eur(360_000), eur(210_000)));
    let complete: Vec<u32> = analysis
        .trend(ReportScope::All, usize::MAX)
        .unwrap()
        .iter()
        .filter(|point| point.complete)
        .map(|point| analysis.periods(ReportScope::All)[point.period_index].start.month())
        .collect();
    assert!(!complete.contains(&3) && !complete.contains(&8), "{complete:?}");
}

#[test]
fn no_money_vanishes_from_every_figure_in_any_selection() {
    let Year { mut database, depots, silent, .. } = realistic_year();
    // An account whose bank gave a shorter history, a card bill for a card
    // not in Kontofux, money to an account in another currency.
    let late = database.add_account("Bank", "Late".to_string(), AccountType::Checking, eur(0));
    database.account_mut(late).unwrap().iban = Some(iban(11));
    let to = |iban: &str, tx: Transaction| Transaction { counterparty_iban: Some(iban.to_string()), ..tx };
    for month in 2..=11 {
        push(&mut database, to(&iban(11), tx(GIRO, "Me", "", -10_000, date(2026, month, 20))));
        if month >= 9 {
            push(&mut database, to(GIRO_IBAN, tx(late, "Me", "", 10_000, date(2026, month, 20))));
            push(&mut database, tx(late, "Bäcker", "", -9_000, date(2026, month, 22)));
        }
    }
    push(&mut database, tx(GIRO, "American Express", "Abrechnung", -55_000, date(2026, 6, 18)));
    let usd = Currency::new("USD").unwrap();
    let dollars = database.add_account("Bank", "Dollars".to_string(), AccountType::Checking, Money::zero(usd));
    database.account_mut(dollars).unwrap().iban = Some(iban(12));
    push(&mut database, to(&iban(12), tx(GIRO, "Me", "", -100_000, date(2026, 7, 3))));
    let analysis = Analysis::build(&database, MID_DECEMBER);
    let depot_ids: Vec<u64> = depots.iter().map(|(id, _)| *id).collect();
    let accounts: Vec<u64> = database.accounts().map(|account| account.id).collect();
    let groups = database.account_groups.iter().map(|group| ReportScope::Group(group.id));
    let scopes: Vec<ReportScope> = [ReportScope::All]
        .into_iter()
        .chain(groups)
        .chain(accounts.iter().map(|&id| ReportScope::Account(id)))
        .collect();
    let first_of = |account: u64| {
        database.transactions.iter().filter(|tx| tx.account_id == account).map(|tx| tx.booking_date).min()
    };

    for scope in scopes {
        let in_scope = |account: u64| match scope {
            ReportScope::All => true,
            ReportScope::Group(id) => database.group_of(account).map(|group| group.id) == Some(id),
            ReportScope::Account(id) => account == id,
        };
        for (index, period) in analysis.periods(scope).iter().enumerate() {
            let counted: Vec<Vec<u64>> = [
                Selection::Income,
                Selection::Spending,
                Selection::Savings(Direction::In),
                Selection::Savings(Direction::Out),
                Selection::OtherAccounts(Direction::In),
                Selection::OtherAccounts(Direction::Out),
            ]
            .into_iter()
            .map(|selection| analysis.drill_down(scope, index, selection))
            .collect();
            let r = report(&analysis, scope, index);
            for tx in
                database.transactions.iter().filter(|tx| in_scope(tx.account_id) && period.contains(tx.booking_date))
            {
                if tx.amount.is_zero() {
                    continue;
                }
                let at = format!("{scope:?} {} {tx:?}", period.start);
                if tx.amount.currency() != r.currency {
                    assert!(r.excluded_currencies.contains(&tx.amount.currency()), "{at}");
                    continue;
                }
                let times = counted.iter().filter(|ids| ids.contains(&tx.id)).count();
                if times == 1 {
                    continue;
                }
                assert_eq!(times, 0, "{at}: in more than one figure");
                // Internal: its other side is in the selection, at that time.
                let assignment = analysis.assignment(tx.id).unwrap();
                let present =
                    |account: u64| in_scope(account) && first_of(account).is_some_and(|first| first <= period.end);
                let internal = match assignment.transfer.map(|transfer| transfer.counterpart) {
                    Some(TransferCounterpart::Account(other)) => {
                        present(other) || (in_scope(other) && depot_ids.contains(&other))
                    }
                    _ if assignment.source == crate::reports::AssignmentSource::SecuritiesTrade => {
                        depot_ids.iter().all(|&depot| in_scope(depot))
                    }
                    // The bill of a card that books no payments, with it.
                    _ if silent.1.contains(&tx.id) => present(silent.0),
                    _ => false,
                };
                assert!(internal, "{at}: in no figure");
            }
        }
    }
}

#[test]
fn a_tax_refund_is_income_and_leaves_the_spending_of_the_period_alone() {
    let mut database = database();
    let day = |d| date(2026, 2, d);
    push(&mut database, tx(GIRO, "ACME GmbH", "Gehalt", 300_000, day(1)));
    push(&mut database, tx(GIRO, "Hausverwaltung", "Miete", -120_000, day(2)));
    push(&mut database, tx(GIRO, "REWE Markt", "", -60_000, day(3)));
    push(&mut database, tx(GIRO, "Finanzamt", "Steuererstattung 2025", 200_000, day(10)));
    let analysis = Analysis::build(&database, day(20));

    let r = report(&analysis, ReportScope::All, 0);

    assert_eq!((r.spending, r.income), (eur(180_000), eur(500_000)));
    let refunds = r.income_by_category.iter().find(|line| line.kind == LineKind::Refunds).unwrap();
    let taxes = LineKind::Category(key(&database, BuiltinCategory::TaxesFees));
    assert_eq!((refunds.amount, refunds.children[0].kind), (eur(200_000), taxes));
    assert!(r.spending_by_category.iter().all(|line| !line.amount.is_negative()));
}

#[test]
fn a_salary_taken_back_lowers_income_without_the_users_help() {
    let by_payer = |purpose: &str, minor: i64, d: u32| Transaction {
        counterparty_iban: Some(iban(900)),
        ..tx(GIRO, "ACME GmbH", purpose, minor, date(2026, 2, d))
    };
    for reversal in
        [by_payer("Rückbuchung", -300_000, 3), tx(GIRO, "Bank", "Storno Gehalt Februar", -300_000, date(2026, 2, 3))]
    {
        let mut database = database();
        push(&mut database, by_payer("Gehalt", 300_000, 2));
        let id = push(&mut database, reversal);
        push(&mut database, by_payer("Gehalt", 300_000, 4));
        push(&mut database, tx(GIRO, "REWE Markt", "", -150_000, date(2026, 2, 5)));
        let analysis = Analysis::build(&database, date(2026, 2, 20));

        let point = analysis.trend(ReportScope::All, 1).unwrap()[0];

        assert_eq!((point.income, point.spending), (eur(300_000), eur(150_000)), "{:?}", analysis.assignment(id));
    }
    // A payment to the employer that isn't a salary stays spending.
    let mut database = database();
    push(&mut database, by_payer("Gehalt", 300_000, 2));
    push(&mut database, by_payer("Kantine", -4_500, 10));
    let point = Analysis::build(&database, date(2026, 2, 20)).trend(ReportScope::All, 1).unwrap()[0];
    assert_eq!((point.income, point.spending), (eur(300_000), eur(4_500)));
}

#[test]
fn what_went_into_the_selections_depots_is_named() {
    let (mut database, group, savings, _) = retirement();
    let fed =
        Transaction { counterparty_iban: Some(GIRO_IBAN.into()), ..tx(savings, "Me", "", 300_000, date(2026, 2, 1)) };
    push(&mut database, fed);
    push(&mut database, tx(savings, "Broker", "Wertpapierkauf IE00B4L5Y983", -250_000, date(2026, 2, 3)));
    push(&mut database, tx(savings, "Broker", "Wertpapierverkauf IE00B4L5Y983", 20_000, date(2026, 2, 9)));
    let analysis = Analysis::build(&database, date(2026, 2, 20));

    let r = report(&analysis, group, 0);
    assert_eq!((r.left_over, r.invested, r.with_depots), (eur(300_000), eur(230_000), true));
    let alone = report(&analysis, ReportScope::Account(savings), 0);
    assert_eq!((alone.invested, alone.with_depots), (eur(0), false), "moved money there");
}

#[test]
fn a_savings_plan_is_savings_even_without_an_identifier() {
    let mut database = database();
    push(&mut database, tx(GIRO, "Fondsbank", "Sparplan 4711", -10_000, date(2026, 2, 4)));
    push(&mut database, tx(GIRO, "Fondsbank", "Fondssparplan 4711", -10_000, date(2026, 2, 5)));
    // A rule can't tell this one from a fund's; the user files it once.
    push(&mut database, tx(GIRO, "Lena Schmidt", "Sparplan Führerschein", -5_000, date(2026, 2, 3)));
    let r = report(&Analysis::build(&database, date(2026, 2, 20)), ReportScope::All, 0);
    assert_eq!((r.spending, r.moved_out), (eur(0), eur(25_000)));
}

#[test]
fn a_card_without_any_transactions_paid_by_transfer_is_spending() {
    let mut database = database();
    let card = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    database.account_mut(card).unwrap().iban = Some(iban(5));
    for month in 1..=4 {
        let paid = tx(GIRO, "Bank", "Ausgleich", -80_000, date(2026, month, 1));
        push(&mut database, Transaction { counterparty_iban: Some(iban(5)), ..paid });
    }
    let analysis = Analysis::build(&database, date(2026, 4, 20));

    let spending: Vec<Money> =
        analysis.trend(ReportScope::All, usize::MAX).unwrap().iter().map(|point| point.spending).collect();

    assert_eq!(spending, [eur(80_000); 4], "its purchases are missing");
}

#[test]
fn a_card_bill_without_the_cards_own_booking_is_never_guessed_away() {
    let mut database = database();
    let visa = database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    let plain = database.add_account("Cards", "Kreditkarte".to_string(), AccountType::CreditCard, eur(0));
    push(&mut database, tx(visa, "Zalando SE", "", -10_000, date(2026, 2, 2)));
    push(&mut database, tx(plain, "Thalia", "", -20_000, date(2026, 2, 3)));
    // Both cards book their payments: a bill without one is another card's.
    for card in [visa, plain] {
        let paid = tx(card, "Zahlung erhalten", "Kreditkartenabrechnung", 30_000, date(2026, 1, 28));
        let paid = push(&mut database, paid);
        database
            .set_transfer_marks(&std::collections::HashSet::from([paid]), Some(crate::reports::TransferMark::Transfer));
    }
    // Maybe for a second Visa card that isn't in Kontofux.
    push(&mut database, tx(GIRO, "Barclays Visa", "Kreditkartenabrechnung", -80_000, date(2026, 2, 25)));
    let analysis = Analysis::build(&database, date(2026, 2, 27));

    let all = report(&analysis, ReportScope::All, analysis.current_period(ReportScope::All));
    assert_eq!((all.spending, all.moved_out), (eur(30_000), eur(80_000)), "visible, never in no figure");
    assert_eq!(
        all.moved_out_by_account[0].children[0].kind,
        LineKind::Account(TransferCounterpart::Unknown),
        "two cards may be meant"
    );
}

#[test]
fn a_reversal_of_something_other_than_the_salary_stays_spending() {
    let mut database = database();
    let salary = Transaction {
        counterparty_iban: Some(iban(900)),
        ..tx(GIRO, "ACME GmbH", "Gehalt", 300_000, date(2026, 2, 2))
    };
    push(&mut database, salary);
    push(
        &mut database,
        tx(GIRO, "Deutsche Rentenversicherung", "Storno Rentenversicherung", -30_000, date(2026, 2, 6)),
    );
    push(&mut database, tx(GIRO, "Kantine", "Storno Gehaltsvorschuss Kantine", -5_000, date(2026, 2, 7)));
    let point = Analysis::build(&database, date(2026, 2, 20)).trend(ReportScope::All, 1).unwrap()[0];
    assert_eq!((point.income, point.spending), (eur(300_000), eur(35_000)));
}
