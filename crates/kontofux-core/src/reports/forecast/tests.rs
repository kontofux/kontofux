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

// The forecast's figures for the current period, on small hand-made
// histories with an injected today. Those over two periods are tested in
// `outlook`.

use super::*;
use crate::reports::salary::add_months;
use crate::reports::{Cadence, ExpectedPayment, ManualRecurring, PayDay, PayeeKey, SeriesKey, SeriesStatus, Shift};
use crate::{BookingStatus, TransactionProvenance, TransactionSource};
use crate::{Database, Transaction};

const GIRO: u64 = 1;
const SAVINGS: u64 = 2;
const SAVINGS_IBAN: &str = "DE02120300000000202051";

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A checking account with `balance` and a savings account, calendar
/// months.
fn database(balance: i64) -> Database {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(balance));
    database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(1_000_000));
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database
}

fn tx(counterparty: &str, minor: i64, day: Date) -> Transaction {
    Transaction {
        account_id: GIRO,
        counterparty: counterparty.to_string(),
        amount: eur(minor),
        booking_date: day,
        status: BookingStatus::Booked,
        ..Transaction::default()
    }
}

fn push(database: &mut Database, mut tx: Transaction) {
    tx.id = database.transactions.len() as u64 + 1;
    database.transactions.push(tx);
}

/// August to October 2026 with rent on the 1st (also in November), a
/// phone bill on the 20th and everyday spending of 10, 20 and 30 € per
/// day; 2,000 € on the account.
fn history() -> Database {
    let mut database = database(200_000);
    for (month, per_day) in [(8, 1_000), (9, 2_000), (10, 3_000)] {
        let days = i64::from(date(2026, month, 1).days_in_month());
        push(&mut database, tx("Hausverwaltung", -95_000, date(2026, month, 1)));
        push(&mut database, tx("Telekom", -3_995, date(2026, month, 20)));
        push(&mut database, tx(&format!("Laden {month}"), -per_day * days, date(2026, month, 12)));
    }
    push(&mut database, tx("Hausverwaltung", -95_000, date(2026, 11, 1)));
    database
}

/// What the outlook says about the current period.
#[derive(Debug)]
pub(in crate::reports) struct Current {
    pub period_end: Date,
    pub days_left: i64,
    pub balance_now: Money,
    pub due: Vec<ExpectedPayment>,
    pub due_in: Money,
    pub due_out: Money,
    pub ahead: Vec<AheadPayment>,
    pub projection: Option<Projection>,
    pub actual: Vec<ForecastDay>,
    pub shortfall: Option<Shortfall>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::reports) struct Projection {
    pub expected_end: Money,
    pub low_end: Money,
    pub high_end: Money,
    /// Usual everyday money out over the days left.
    pub everyday_out: Money,
    pub per_day: Option<Money>,
    pub periods: usize,
    pub days: Vec<ProjectedDay>,
}

pub(in crate::reports) fn current(analysis: &Analysis, scope: ReportScope) -> Option<Current> {
    let outlook = analysis.outlook(scope).unwrap()?;
    let period = outlook.periods[0];
    let today = analysis.today();
    let expected = outlook.balance_now.minor() + period.coming_in.minor() - period.going_out.minor();
    let projection = outlook.everyday_from.map(|periods| Projection {
        expected_end: period.expected_end,
        low_end: period.low_end,
        high_end: period.high_end,
        everyday_out: Money::from_minor(expected - period.expected_end.minor(), period.expected_end.currency()),
        per_day: outlook.per_day,
        periods,
        days: outlook.days.iter().copied().filter(|day| day.date <= period.end).collect(),
    });
    Some(Current {
        period_end: period.end,
        days_left: today.days_until(period.end),
        balance_now: outlook.balance_now,
        due: outlook.payments_in(0).to_vec(),
        due_in: period.coming_in,
        due_out: period.going_out,
        ahead: outlook.ahead,
        projection,
        actual: outlook.actual,
        shortfall: period.lowest.shortfall(),
    })
}

fn forecast(database: &Database, today: Date, scope: ReportScope) -> Current {
    current(&Analysis::build(database, today), scope).expect("a checking account")
}

#[test]
fn the_end_is_now_plus_payments_due_minus_usual_everyday_spending() {
    let mut database = history();
    push(&mut database, Transaction { status: BookingStatus::Pending, ..tx("Tankstelle", -5_000, date(2026, 11, 16)) });
    let today = date(2026, 11, 17);

    let forecast = forecast(&database, today, ReportScope::All);

    assert_eq!(forecast.balance_now, eur(195_000), "the savings account isn't spending money; pending counts");
    assert_eq!((forecast.period_end, forecast.days_left), (date(2026, 11, 30), 13));
    assert_eq!(forecast.due.len(), 1, "the rent was paid on 1 November: {:#?}", forecast.due);
    assert_eq!((forecast.due[0].name.as_str(), forecast.due[0].date), ("Telekom", date(2026, 11, 20)));
    assert_eq!((forecast.due_out, forecast.due_in), (eur(3_995), eur(0)));
    let projection = forecast.projection.expect("three complete months");
    // Everyday spending over 13 days at 10, 20 and 30 € per day.
    assert_eq!(projection.periods, 3);
    assert_eq!(projection.everyday_out, eur(26_000));
    assert_eq!(projection.expected_end, eur(195_000 - 3_995 - 26_000));
    assert_eq!(projection.low_end, eur(195_000 - 3_995 - 32_500), "upper quartile of spending");
    assert_eq!(projection.high_end, eur(195_000 - 3_995 - 19_500), "lower quartile of spending");
    assert_eq!(projection.per_day, Some(eur((195_000 - 3_995) / 14)), "13 days and today");

    let days = &projection.days;
    assert_eq!(days.len(), 14);
    assert_eq!((days[0].date, days[0].expected), (today, eur(195_000)), "starts at the balance now");
    assert_eq!(days[13].expected, projection.expected_end);
    assert_eq!((days[13].low, days[13].high), (projection.low_end, projection.high_end));
    assert_eq!(days[2].expected, eur(195_000 - 4_000), "20 € a day before the bill");
    assert_eq!(days[3].expected, eur(195_000 - 6_000 - 3_995), "the bill on 20 November");
}

#[test]
fn a_payment_the_bank_shows_ahead_is_counted_once() {
    let mut database = history();
    // The phone bill for 20 November is already pending on the 17th.
    push(&mut database, Transaction { status: BookingStatus::Pending, ..tx("Telekom", -3_995, date(2026, 11, 20)) });

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    assert_eq!(forecast.balance_now, eur(200_000 - 3_995));
    assert!(forecast.due.is_empty(), "{:#?}", forecast.due);
    let projection = forecast.projection.unwrap();
    assert_eq!(projection.expected_end, eur(200_000 - 3_995 - 26_000));
}

#[test]
fn without_three_complete_periods_only_payments_due_are_known() {
    let mut database = database(100_000);
    for month in [9, 10, 11] {
        push(&mut database, tx("Telekom", -3_995, date(2026, month, 2)));
        push(&mut database, tx("Laden", -12_345 * i64::from(month), date(2026, month, 5)));
    }
    // August started before the earliest transaction: only September and
    // October are complete.
    push(&mut database, tx("Erste Buchung", -100, date(2026, 8, 2)));

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    assert_eq!(forecast.projection, None);
    assert_eq!(forecast.due.len(), 0, "paid on 2 November");
    assert_eq!(forecast.actual.last().map(|d| d.balance), Some(eur(100_000)));
}

#[test]
fn per_day_is_never_negative_and_the_last_day_has_no_spending_left() {
    let mut database = history();
    database.account_mut(GIRO).unwrap().balance = eur(-50_000);

    let overdrawn = forecast(&database, date(2026, 11, 17), ReportScope::All).projection.unwrap();
    assert_eq!(overdrawn.per_day, Some(eur(0)));
    assert!(overdrawn.expected_end.is_negative());

    let last_day = forecast(&database, date(2026, 11, 30), ReportScope::All);
    assert_eq!(last_day.days_left, 0);
    let projection = last_day.projection.unwrap();
    assert_eq!(projection.everyday_out, eur(0));
    assert_eq!(projection.expected_end, eur(-50_000 - 3_995), "the phone bill is late, still due");
    assert_eq!(last_day.due[0].date, date(2026, 11, 20));
    assert_eq!(projection.days.len(), 1);
}

#[test]
fn the_balance_so_far_is_traced_back_from_now() {
    let mut database = history();
    push(&mut database, tx("Laden", -2_500, date(2026, 11, 10)));

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    let actual = &forecast.actual;
    assert_eq!(actual.len(), 17, "1 to 17 November");
    assert_eq!(actual[0], ForecastDay { date: date(2026, 11, 1), balance: eur(202_500) });
    assert_eq!(actual[8].balance, eur(202_500), "9 November");
    assert_eq!(actual[9].balance, eur(200_000), "10 November");
    assert_eq!(actual[16].balance, eur(200_000));
}

/// The line so far starts where the balance history's does.
#[test]
fn the_balance_so_far_starts_where_it_is_known() {
    let mut database = history();
    let card = database.add_account("Bank", "Card".to_string(), AccountType::CreditCard, eur(-3_000));
    database.account_mut(card).unwrap().balance_date = Some(date(2026, 11, 17));
    let source = TransactionSource::BankSync { connection_id: 1 };
    let provenance = TransactionProvenance { source, origin_account_id: Some(card), ..Default::default() };
    push(&mut database, Transaction { account_id: card, provenance, ..tx("Laden", -3_000, date(2026, 11, 10)) });
    push(&mut database, Transaction { status: BookingStatus::Pending, ..tx("Laden", -700, date(2026, 11, 12)) });

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    let actual: Vec<(u32, i64)> = forecast.actual.iter().map(|day| (day.date.day(), day.balance.minor())).collect();
    assert_eq!(actual[..3], [(10, 197_000), (11, 197_000), (12, 196_300)]);
    assert_eq!((actual.len(), actual.last()), (8, Some(&(17, 196_300))));
}

/// Some cash with a typed balance counts in it from the period's start, as
/// in the balance history.
#[test]
fn the_balance_so_far_counts_cash_with_only_a_balance() {
    let mut database = history();
    let cash = database.add_account("Home", "Cash".to_string(), AccountType::Cash, eur(5_000));
    let today = date(2026, 11, 17);
    let all = forecast(&database, today, ReportScope::All);
    assert_eq!((all.actual.len(), all.actual[0].balance), (17, eur(205_000)));
    // In a group with nothing but accounts kept by hand, the line starts with
    // the first entry of any, whatever else is in it: as in the chart.
    let wallet = database.add_account("Home", "Wallet".to_string(), AccountType::Cash, eur(1_000));
    push(&mut database, Transaction { account_id: wallet, ..tx("Kiosk", -300, date(2026, 11, 9)) });
    let usd = Money::from_minor(100, Currency::new("USD").unwrap());
    database.add_account("Home", "Dollars".to_string(), AccountType::Cash, usd);
    database.add_account("Home", "Depot".to_string(), AccountType::Depot, eur(0));
    let home = database.group_of(cash).unwrap().id;
    let group = forecast(&database, today, ReportScope::Group(home));
    assert_eq!(group.actual[0], ForecastDay { date: date(2026, 11, 9), balance: eur(6_000) });
    let ids: Vec<u64> = database.group(home).unwrap().accounts.iter().map(|account| account.id).collect();
    let chart = database.balance_history(Some(&ids), crate::BalancePeriod::Day, today).unwrap();
    let chart: Vec<(Date, Money)> = chart.points.iter().map(|point| (point.period_start, point.balance)).collect();
    let chart: Vec<_> = chart.into_iter().filter(|(_, balance)| balance.currency() == Currency::EUR).collect();
    assert_eq!(group.actual.iter().map(|day| (day.date, day.balance)).collect::<Vec<_>>(), chart);
    let alone = forecast(&database, today, ReportScope::Account(cash));
    assert_eq!(alone.actual, [ForecastDay { date: today, balance: eur(5_000) }]);
}

#[test]
fn transfers_to_savings_are_due_payments_and_internal_ones_cancel() {
    let mut database = history();
    for month in 7..=10 {
        push(
            &mut database,
            Transaction {
                counterparty_iban: Some(SAVINGS_IBAN.to_string()),
                ..tx("Me", -20_000, date(2026, month, 25))
            },
        );
    }

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    assert_eq!(forecast.due.len(), 2, "{:#?}", forecast.due);
    assert_eq!(forecast.due_out, eur(3_995 + 20_000));
    assert_eq!(forecast.projection.unwrap().everyday_out, eur(26_000), "the transfers aren't everyday spending");
}

#[test]
fn card_bills_paired_with_the_card_cancel_and_the_estimate_follows_the_balance() {
    let mut database = history();
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    // Purchases that aren't a recurring payment, and the bill: no IBANs,
    // found by pair matching.
    for (month, amount, day) in [(8, 4_000, 5), (9, 6_000, 14), (10, 5_000, 22)] {
        let shop = format!("Shop {month}");
        push(&mut database, Transaction { account_id: card, ..tx(&shop, -amount, date(2026, month, day)) });
        push(&mut database, tx("Kartenabrechnung", -amount, date(2026, month, 28)));
        push(&mut database, Transaction { account_id: card, ..tx("Ausgleich", amount, date(2026, month, 29)) });
    }
    let analysis = Analysis::build(&database, date(2026, 11, 17));
    let bill = database.transactions.iter().find(|t| t.counterparty == "Kartenabrechnung").unwrap();
    let paired = analysis.assignment(bill.id).unwrap().transfer.map(|t| t.counterpart);
    assert_eq!(paired, Some(crate::reports::TransferCounterpart::Account(card)));

    // Card purchases are everyday money out of both accounts together;
    // of the checking account alone, the bills are (its balance pays
    // them). Either way the median month (September) spent 6,000 more
    // than without the card: (60,000 + 6,000) × 13 / 30 days.
    let expected = eur(28_600);
    for scope in [ReportScope::All, ReportScope::Account(GIRO)] {
        let forecast = current(&analysis, scope).expect("a checking account");
        assert_eq!(forecast.projection.unwrap().everyday_out, expected, "{scope:?}");
    }
}

#[test]
fn a_scope_without_a_spending_account_has_no_forecast() {
    let analysis = Analysis::build(&history(), date(2026, 11, 17));

    assert!(current(&analysis, ReportScope::Account(SAVINGS)).is_none());
    assert!(current(&analysis, ReportScope::Account(GIRO)).is_some());
}

/// A salary on the last banking day of each month since August 2025.
fn salaried(today: Date) -> Database {
    let mut database = history();
    database.set_period_mode(PeriodMode::Salary).unwrap();
    let pay_day = PayDay::DayOfMonth { day: 31, shift: Shift::Earlier };
    for offset in 0..16 {
        let (year, month) = add_months(2025, 8, offset);
        let day = pay_day.date_in(year as i32, month);
        if day <= today {
            push(
                &mut database,
                Transaction { transaction_code: Some("153".to_string()), ..tx("ACME GmbH", 320_000, day) },
            );
        }
    }
    database
}

#[test]
fn the_salary_that_starts_the_next_period_is_left_out() {
    let today = date(2026, 11, 17);
    let database = salaried(today);

    let analysis = Analysis::build(&database, today);
    let forecast = current(&analysis, ReportScope::All).unwrap();

    assert_eq!(analysis.periods(ReportScope::All)[analysis.current_period(ReportScope::All)].start, date(2026, 10, 30));
    assert_eq!(forecast.period_end, date(2026, 11, 29), "the day before the salary on 30 November");
    assert!(forecast.due.iter().all(|p| p.name != "ACME GmbH"), "{:#?}", forecast.due);
    assert_eq!(forecast.due_in, eur(0));
    assert!(forecast.projection.is_some());
}

#[test]
fn an_ended_subscription_is_neither_due_nor_everyday_spending() {
    let mut database = history();
    for month in 2..=8 {
        push(&mut database, tx("Fitness Club", -2_999, date(2026, month, 1)));
    }

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    assert!(forecast.due.iter().all(|p| p.name != "Fitness Club"));
    // Nothing everyday in February to July (only the subscription), then
    // 130, 260 and 390 € over the 13 days left: a lasting change.
    let projection = forecast.projection.unwrap();
    assert_eq!(projection.periods, 3);
    assert_eq!(projection.everyday_out, eur(26_000), "the median of 130, 260, 390");
}

// Adversarial histories.

#[test]
fn a_yearly_insurance_by_direct_debit_due_before_the_period_end_is_still_due() {
    let mut database = history();
    for year in [2024, 2025] {
        push(
            &mut database,
            Transaction {
                creditor_id: Some("DE98ZZZ09999999999".to_string()),
                mandate_reference: Some("KFZ-4711".to_string()),
                ..tx("HUK-COBURG", -48_000, date(year, 11, 25))
            },
        );
    }

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    let insurance = forecast.due.iter().find(|p| p.name == "HUK-COBURG").expect("due on 25 November");
    assert_eq!((insurance.date, insurance.amount), (date(2026, 11, 25), eur(-48_000)));
    assert_eq!(forecast.due_out, eur(3_995 + 48_000));
}

#[test]
fn money_coming_in_later_is_not_spendable_per_day_before_it_arrives() {
    // Calendar months: the salary on 30 November is due in this period.
    let today = date(2026, 11, 17);
    let mut database = salaried(today);
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database.account_mut(GIRO).unwrap().balance = eur(13_000);

    let forecast = forecast(&database, today, ReportScope::All);

    let salary = forecast.due.iter().find(|p| p.name == "ACME GmbH").expect("the salary is due on 30 November");
    assert_eq!(salary.date, date(2026, 11, 30));
    let projection = forecast.projection.as_ref().unwrap();
    assert!(projection.expected_end.minor() > 300_000, "the salary counts for the end: {:?}", projection.expected_end);
    // 130 € now, the phone bill (39.95 €) on the 20th: until the salary
    // there is about 6.92 € a day, not a share of the salary.
    assert_eq!(projection.per_day, Some(eur((13_000 - 3_995) / 13)), "{forecast:#?}");
}

#[test]
fn a_big_one_off_purchase_moves_neither_the_expectation_nor_the_range() {
    let mut plain = history();
    for month in [5, 6, 7] {
        let days = i64::from(date(2026, month, 1).days_in_month());
        push(&mut plain, tx("Laden", -2_000 * days, date(2026, month, 12)));
    }
    let mut with_sofa = plain.clone();
    push(&mut with_sofa, tx("Möbelhaus", -250_000, date(2026, 10, 8)));
    let today = date(2026, 11, 17);

    let plain = forecast(&plain, today, ReportScope::All).projection.unwrap();
    let with_sofa = forecast(&with_sofa, today, ReportScope::All).projection.unwrap();

    // The median and quartiles of six periods ignore one odd one.
    assert_eq!(with_sofa.everyday_out, plain.everyday_out);
    assert_eq!((with_sofa.low_end, with_sofa.high_end), (plain.low_end, plain.high_end));
}

#[test]
fn a_payment_dated_after_the_period_end_is_named_but_still_there_at_its_end() {
    let mut database = history();
    // On 28 November the bank already shows the rent for 1 December.
    push(
        &mut database,
        Transaction { status: BookingStatus::Pending, ..tx("Hausverwaltung", -95_000, date(2026, 12, 1)) },
    );

    let forecast = forecast(&database, date(2026, 11, 28), ReportScope::All);

    assert_eq!(forecast.balance_now, eur(200_000), "the rent is paid on 1 December");
    assert!(forecast.due.iter().all(|p| p.name != "Hausverwaltung"), "{:#?}", forecast.due);
    assert_eq!(forecast.actual.last().map(|d| d.balance), Some(eur(200_000)));
    assert_eq!(forecast.actual[0].balance, eur(200_000), "as it was");
    assert!(forecast.ahead.is_empty(), "it counts in the next period");
    let analysis = Analysis::build(&database, date(2026, 11, 28));
    let next = analysis.outlook(ReportScope::All).unwrap().unwrap();
    let next: Vec<_> = next.payments_in(1).iter().map(|p| (p.name.as_str(), p.date, p.amount)).collect();
    assert_eq!(next[0], ("Hausverwaltung", date(2026, 12, 1), eur(-95_000)));
    assert_eq!(next.iter().filter(|(name, ..)| *name == "Hausverwaltung").count(), 1);
}

#[test]
fn a_credit_card_alone_has_a_forecast_without_a_per_day_amount() {
    let mut database = history();
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(-30_000));
    for month in [7, 8, 9, 10] {
        push(
            &mut database,
            Transaction { account_id: card, ..tx(&format!("Shop {month}"), -15_000, date(2026, month, 9)) },
        );
    }

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::Account(card));

    assert_eq!(forecast.balance_now, eur(-30_000));
    assert!(forecast.due.is_empty(), "the rent is paid from the checking account");
    let projection = forecast.projection.unwrap();
    assert_eq!(projection.per_day, None);
    assert!(projection.expected_end.minor() < -30_000);
}

fn usd() -> Currency {
    Currency::new("USD").unwrap()
}

#[test]
fn other_currencies_are_left_out_of_the_forecast() {
    let mut database = history();
    let dollars =
        database.add_account("Bank", "USD".to_string(), AccountType::Checking, Money::from_minor(500_000, usd()));
    for month in 7..=10 {
        push(
            &mut database,
            Transaction {
                account_id: dollars,
                amount: Money::from_minor(-80_000, usd()),
                ..tx("Landlord NYC", 0, date(2026, month, 3))
            },
        );
    }

    let forecast = forecast(&database, date(2026, 11, 17), ReportScope::All);

    assert_eq!(forecast.balance_now, eur(200_000), "the dollar account isn't added");
    assert!(forecast.due.iter().all(|p| p.amount.currency() == Currency::EUR), "{:#?}", forecast.due);
    assert_eq!(forecast.projection.unwrap().everyday_out, eur(26_000));
}

#[test]
fn a_subscription_past_its_grace_window_is_not_due_and_one_within_it_is() {
    let mut database = history();
    for month in 3..=9 {
        push(&mut database, tx("Fitness Club", -2_999, date(2026, month, 5)));
    }

    // Expected on 5 October: possibly ended after 20 October.
    let late = forecast(&database, date(2026, 10, 20), ReportScope::All);
    assert!(late.due.iter().any(|p| p.name == "Fitness Club" && p.date == date(2026, 10, 5)), "{:#?}", late.due);
    let gone = forecast(&database, date(2026, 10, 21), ReportScope::All);
    assert!(gone.due.iter().all(|p| p.name != "Fitness Club"), "{:#?}", gone.due);
}

#[test]
fn a_late_yearly_payment_is_waited_for_fifteen_days_not_half_a_year() {
    // 100 € on the account; an insurance of 480 € by the same mandate each
    // 25 November, not paid this year.
    let mut database = database(10_000);
    for year in [2024, 2025] {
        push(
            &mut database,
            Transaction {
                creditor_id: Some("DE98ZZZ09999999999".to_string()),
                mandate_reference: Some("KFZ-4711".to_string()),
                ..tx("HUK-COBURG", -48_000, date(year, 11, 25))
            },
        );
    }
    let on = |today: Date| {
        let analysis = Analysis::build(&database, today);
        let series = analysis.recurring(ReportScope::All).unwrap().series;
        assert_eq!((series.len(), series[0].status), (1, SeriesStatus::Active), "{today:?}");
        (current(&analysis, ReportScope::All).unwrap(), series[0].is_missed(today))
    };

    let (late, missed) = on(date(2026, 12, 10));
    assert!(!missed, "the 15th day");
    assert_eq!((late.due.len(), late.due_out), (1, eur(48_000)));
    let shortfall = late.shortfall.unwrap();
    assert_eq!((shortfall.amount, shortfall.date), (eur(38_000), date(2026, 12, 10)), "it counts today");

    // On the 16th day, on the 20th and until the series may have ended: in
    // no figure and no warning, but still a yearly payment.
    for today in [date(2026, 12, 11), date(2026, 12, 15), date(2027, 5, 26)] {
        let (forecast, missed) = on(today);
        assert!(missed, "{today:?}");
        assert_eq!((forecast.due.len(), forecast.due_out), (0, eur(0)), "{today:?}");
        assert_eq!(forecast.shortfall, None, "{today:?}");
    }
}

#[test]
fn a_quarterly_payment_marked_by_hand_is_waited_for_as_long() {
    let mut database = database(100_000);
    push(&mut database, tx("Rundfunkbeitrag", -5_508, date(2026, 6, 1)));
    let key =
        SeriesKey { payee: PayeeKey::Name("rundfunkbeitrag".into()), direction: Direction::Out, amount: eur(5_508) };
    let marked = ManualRecurring {
        key,
        cadence: Cadence::Quarterly,
        next: Some(date(2026, 9, 1)),
        transaction: 1,
        earlier: vec![],
    };
    database.set_manual_recurring(None, marked).unwrap();
    let due = |today: Date| -> Vec<Date> {
        forecast(&database, today, ReportScope::All).due.iter().map(|payment| payment.date).collect()
    };
    assert_eq!(due(date(2026, 9, 16)), [date(2026, 9, 1)], "15 days late");
    assert_eq!(due(date(2026, 9, 17)), []);
}

#[test]
fn while_the_salary_is_late_late_payments_are_due_and_it_is_not_among_them() {
    // The November salary (30 November) hasn't come by Thursday 3 December.
    let database = salaried(date(2026, 11, 29));
    let forecast = forecast(&database, date(2026, 12, 3), ReportScope::All);

    assert_eq!(forecast.period_end, date(2026, 12, 3), "it is assumed for the next banking day");
    assert!(forecast.projection.is_some());
    assert!(forecast.due.iter().all(|p| p.date <= date(2026, 12, 3)), "{:#?}", forecast.due);
    assert!(forecast.due.iter().all(|p| p.name != "ACME GmbH"));
}

#[test]
fn one_large_transfer_to_savings_is_no_everyday_spending() {
    let plain = forecast(&history(), date(2026, 11, 17), ReportScope::All).projection.unwrap();
    let mut database = history();
    let to_savings =
        Transaction { counterparty_iban: Some(SAVINGS_IBAN.to_string()), ..tx("Me", -1_000_000, date(2026, 10, 14)) };
    push(&mut database, to_savings);
    push(&mut database, tx("Scalable Capital", -700_000, date(2026, 9, 14)));

    let projection = forecast(&database, date(2026, 11, 17), ReportScope::All).projection.unwrap();

    assert_eq!(projection.everyday_out, plain.everyday_out);
    assert_eq!((projection.low_end, projection.high_end), (plain.low_end, plain.high_end));
}

#[test]
fn a_booked_entry_dated_after_the_period_end_is_listed_too() {
    let mut database = history();
    push(&mut database, tx("Hausverwaltung", -95_000, date(2026, 12, 1)));

    let forecast = forecast(&database, date(2026, 11, 28), ReportScope::All);

    let ahead: Vec<_> = forecast.ahead.iter().map(|p| (p.name.as_str(), p.date)).collect();
    assert_eq!(ahead, [("Hausverwaltung", date(2026, 12, 1))], "counted in no figure, but named");
    assert!(forecast.ahead[0].booked, "the bank's balance has it already");
}
