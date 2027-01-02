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

// The figures of the outlook over two periods. Which payments it counts is
// tested in `planned`.

use super::*;
use crate::reports::planned::tests::{
    add, at, date, eur, link, outlook, payment, scheduled, store, tx, world, GIRO, LANDLORD, SAVINGS, SAVINGS_IBAN,
    TODAY,
};
use crate::reports::salary::add_months;
use crate::reports::{PayDay, PeriodMode, PeriodOwner, Shift};
use crate::{AccountType, BookingStatus, Currency, Database, HeldItems, Transaction};

const SATURDAY: Date = Date::new(2026, 11, 14).unwrap();

fn salary(minor: i64, day: Date) -> Transaction {
    Transaction { transaction_code: Some("153".to_string()), ..tx("ACME GmbH", None, minor, day) }
}

/// The user's example: a salary of 2,800 € on the 30th, 900 € now, 30 € a day
/// for everyday things, and bills over the month; as of `today`.
fn example(today: Date) -> Database {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(90_000));
    database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(0));
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::Salary).unwrap();
    link(&mut database, GIRO, "DE02500105170137075030", at(SATURDAY, 6));
    let pay_day = PayDay::DayOfMonth { day: 30, shift: Shift::Earlier };
    for offset in 0..12 {
        let (year, month) = add_months(2026, 4, offset);
        let year = year as i32;
        let mut bills = vec![
            salary(280_000, pay_day.date_in(year, month)),
            tx("Vermieter", Some(LANDLORD), -125_000, date(year, month, 1)),
            tx("Stadtwerke", None, -9_000, date(year, month, 1)),
            tx("Sparen", Some(SAVINGS_IBAN), -30_000, date(year, month, 1)),
            tx("Telefon", None, -4_000, date(year, month, 20)),
            tx("Versicherung", None, -6_000, date(year, month, 25)),
        ];
        for day in 1..=date(year, month, 1).days_in_month() {
            bills.push(tx(&format!("Laden {year} {month} {day}"), None, -3_000, date(year, month, day)));
        }
        for bill in bills {
            if bill.booking_date <= today {
                add(&mut database, bill);
            }
        }
    }
    let card = scheduled(payment("Visa", "FR1420041010050500013M02606", 78_000), date(2026, 12, 2));
    store(&mut database, GIRO, HeldItems::ScheduledTransfers(vec![card]), at(SATURDAY, 6));
    database
}

/// The expected balance at the end of `day`.
fn on(outlook: &Outlook, day: Date) -> Money {
    outlook.days.iter().find(|projected| projected.date == day).unwrap().expected
}

/// What holds for every outlook.
fn check(outlook: &Outlook, today: Date) {
    let [current, next] = &outlook.periods;
    assert_eq!(current.end.add_days(1), next.start);
    assert_eq!((outlook.days[0].date, outlook.days.last().unwrap().date), (today, next.end));
    assert!(outlook.days.windows(2).all(|pair| pair[0].date.add_days(1) == pair[1].date));
    let lowest = |from: Date, to: Date| {
        outlook.days.iter().filter(|day| (from..=to).contains(&day.date)).map(|day| day.expected.minor()).min()
    };
    for (point, from, to) in [(current.lowest, current.start, current.end), (next.lowest, next.start, next.end)] {
        assert_eq!(Some(point.balance.minor()), lowest(from, to));
        assert_eq!(on(outlook, point.date), point.balance);
        let below = outlook.days.iter().find(|day| (from..=to).contains(&day.date) && day.expected.is_negative());
        assert_eq!(point.below_zero_from, below.map(|day| day.date));
    }
    for day in &outlook.days {
        assert!(day.low.minor() <= day.expected.minor() && day.expected.minor() <= day.high.minor());
        // The day's last payment leaves what the day ends with.
        let last = outlook.payments.iter().rfind(|payment| payment.date.max(today) == day.date);
        assert!(last.is_none_or(|payment| payment.balance_after == day.expected), "{day:?} {last:?}");
    }
}

#[test]
fn the_worked_example_to_the_cent() {
    let database = example(SATURDAY);
    let outlook = outlook(&database, SATURDAY, ReportScope::Account(GIRO));
    check(&outlook, SATURDAY);
    for (day, expected) in [
        (date(2026, 11, 14), 90_000),
        (date(2026, 11, 20), 68_000),
        (date(2026, 11, 25), 47_000),
        (date(2026, 11, 29), 35_000),
        (date(2026, 11, 30), 312_000),
        (date(2026, 12, 1), 145_000),
        (date(2026, 12, 2), 64_000),
        (date(2026, 12, 6), 52_000),
        (date(2026, 12, 21), 3_000),
        (date(2026, 12, 29), -27_000),
    ] {
        assert_eq!(on(&outlook, day), eur(expected), "{day:?}\n{:#?}", outlook.payments);
    }
    let [current, next] = outlook.periods;
    assert_eq!((current.start, current.end), (date(2026, 10, 30), date(2026, 11, 29)));
    assert_eq!((next.start, next.end), (date(2026, 11, 30), date(2026, 12, 29)));
    let point = |date, minor, below_zero_from| LowPoint { date, balance: eur(minor), below_zero_from };
    assert_eq!(current.lowest, point(date(2026, 11, 29), 35_000, None));
    assert_eq!(next.lowest, point(date(2026, 12, 29), -27_000, Some(date(2026, 12, 23))));
    assert_eq!((current.expected_end, next.expected_end), (eur(35_000), eur(-27_000)));
    assert_eq!(outlook.late_salary, None);
    let salaries = outlook.payments.iter().filter(|payment| payment.source == ExpectedSource::Salary);
    let salaries: Vec<(Date, Money)> = salaries.map(|salary| (salary.date, salary.amount)).collect();
    assert_eq!(salaries, [(date(2026, 11, 30), eur(280_000))]);
    assert_eq!(outlook.payments.iter().filter(|payment| payment.name == "ACME GmbH").count(), 1);
}

#[test]
fn the_periods_payments_add_up() {
    let outlook = outlook(&example(SATURDAY), SATURDAY, ReportScope::Account(GIRO));
    let [current, next] = outlook.periods;
    assert_eq!((current.coming_in, current.going_out), (eur(0), eur(10_000)));
    assert_eq!((next.coming_in, next.going_out), (eur(280_000), eur(164_000 + 78_000 + 10_000)));
    assert_eq!((outlook.payments_in(0).len(), outlook.payments_in(1).len()), (2, 7));
    assert_eq!(outlook.payments_in(1)[0].source, ExpectedSource::Salary);
    assert_eq!(outlook.balance_now, eur(90_000));
    // 800 € are left after the bills, for 16 days with today.
    assert_eq!(outlook.per_day, Some(eur(80_000 / 16)));
}

#[test]
fn a_payment_in_the_middle_of_the_next_period_counts_for_its_lowest_balance() {
    // Salary of 2,000 € on the 30th, rent of 1,200 € on the 1st, insurance of
    // 900 € on the 15th, and nothing else; as of 20 November.
    let today = date(2026, 11, 20);
    let mut database = world();
    database.set_period_mode(PeriodMode::Salary).unwrap();
    let pay_day = PayDay::DayOfMonth { day: 30, shift: Shift::Earlier };
    for month in 4..=11 {
        for bill in [
            tx("Vermieter", Some(LANDLORD), -120_000, date(2026, month, 1)),
            tx("Versicherung", None, -90_000, date(2026, month, 15)),
            salary(200_000, pay_day.date_in(2026, month)),
        ] {
            if bill.booking_date <= today {
                add(&mut database, bill);
            }
        }
    }
    let with_balance = |minor| {
        let mut database = database.clone();
        database.account_mut(GIRO).unwrap().balance = eur(minor);
        let outlook = outlook(&database, today, ReportScope::Account(GIRO));
        check(&outlook, today);
        outlook
    };
    // 250 € + 2,000 € - 1,200 € = 1,050 €, and 150 € from the 15th on.
    let enough = with_balance(25_000);
    let next = enough.periods[1];
    assert_eq!((next.start, next.end), (date(2026, 11, 30), date(2026, 12, 29)));
    let fifteenth = date(2026, 12, 15);
    assert_eq!(next.lowest, LowPoint { date: fifteenth, balance: eur(15_000), below_zero_from: None });
    assert_eq!(enough.shortfall(), None);
    // 50 € + 2,000 € - 1,200 € = 850 €, but 900 € are due on the 15th.
    let short = with_balance(5_000);
    assert_eq!(on(&short, date(2026, 12, 14)), eur(85_000));
    let lowest = LowPoint { date: fifteenth, balance: eur(-5_000), below_zero_from: Some(fifteenth) };
    assert_eq!(short.periods[1].lowest, lowest);
    let warning = Attention::NextShortfall(Shortfall { amount: eur(5_000), date: fifteenth });
    assert_eq!(short.shortfall(), Some(warning));
}

#[test]
fn a_shortage_only_in_the_next_period_is_the_lesser_warning() {
    let mut database = example(SATURDAY);
    let outlook = |database: &Database| outlook(database, SATURDAY, ReportScope::Account(GIRO)).shortfall();
    let short = |minor, day| Shortfall { amount: eur(minor), date: day };
    assert_eq!(outlook(&database), Some(Attention::NextShortfall(short(27_000, date(2026, 12, 23)))));
    database.account_mut(GIRO).unwrap().balance = eur(40_000);
    assert_eq!(outlook(&database), Some(Attention::Shortfall(short(15_000, date(2026, 11, 25)))));
    database.account_mut(GIRO).unwrap().balance = eur(500_000);
    assert_eq!(outlook(&database), None);
}

#[test]
fn a_sum_does_not_hide_the_account_that_runs_dry() {
    let mut database = example(SATURDAY);
    let analysis = Analysis::build(&database, SATURDAY);
    assert_eq!(analysis.account_outlooks(ReportScope::All).unwrap(), [], "only one account: the forecast is its");
    let second = database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(500_000));
    database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(-1_000));
    // An account alone may follow other periods; its row doesn't.
    database.set_scope_period_mode(PeriodOwner::Account(GIRO), Some(PeriodMode::CalendarMonth)).unwrap();
    let analysis = Analysis::build(&database, SATURDAY);
    let all = analysis.outlook(ReportScope::All).unwrap().unwrap();
    assert_eq!(all.shortfall(), None);
    let accounts = analysis.account_outlooks(ReportScope::All).unwrap();
    assert_eq!(accounts.iter().map(|one| one.account).collect::<Vec<_>>(), [GIRO, second], "not the card");
    assert_eq!(accounts[0].periods[1].lowest.balance, eur(-27_000));
    assert_eq!(accounts[1].periods[1].lowest.balance, eur(500_000));
    for account in accounts {
        assert_eq!(account.periods.map(|period| (period.start, period.end)), all.periods.map(|p| (p.start, p.end)));
    }
}

#[test]
fn a_late_salary_is_assumed_for_the_next_banking_day() {
    // Due on Monday 30 November; it is Friday.
    let friday = date(2026, 12, 4);
    let mut database = example(date(2026, 11, 29));
    let outlook = outlook(&database, friday, ReportScope::Account(GIRO));
    check(&outlook, friday);
    let late = outlook.late_salary.expect("no salary since 30 October");
    assert_eq!((late.expected, late.assumed), (date(2026, 11, 30), date(2026, 12, 7)));
    assert_eq!(outlook.periods[1].start, date(2026, 12, 7));
    assert_eq!(outlook.periods[1].end, date(2026, 12, 29), "the one after is due as usual");
    assert_eq!(on(&outlook, date(2026, 12, 7)).minor() - on(&outlook, date(2026, 12, 6)).minor(), 277_000);
    // The late rent, electricity, savings and the card count today.
    assert_eq!(outlook.days[0].expected, eur(90_000 - 164_000 - 78_000));
    let without = late.without.unwrap();
    let last = outlook.periods[1];
    assert_eq!((without.date, without.balance), (last.end, eur(last.expected_end.minor() - 280_000)));
    assert_eq!(without.below_zero_from, Some(friday));
    assert_eq!(outlook.per_day, None, "nobody knows for how many days");

    // On the day itself it may still come: it is assumed for the next.
    let monday = date(2026, 11, 30);
    let today = super::super::planned::tests::outlook(&database, monday, ReportScope::Account(GIRO));
    check(&today, monday);
    assert_eq!(today.periods[1].start, date(2026, 12, 1));

    add(&mut database, salary(280_000, friday));
    let arrived = super::super::planned::tests::outlook(&database, friday, ReportScope::Account(GIRO));
    check(&arrived, friday);
    assert_eq!(arrived.late_salary, None);
    assert_eq!(arrived.periods[1].start, date(2026, 12, 30));
}

#[test]
fn a_salary_on_another_account_is_not_counted_on_this_one() {
    let mut database = example(SATURDAY);
    let second = database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(50_000));
    let other = outlook(&database, SATURDAY, ReportScope::Account(second));
    assert_eq!(other.periods[0].end, date(2026, 11, 29), "the same periods");
    assert!(other.payments.is_empty(), "{:#?}", other.payments);
    assert_eq!(other.periods[1].expected_end, eur(50_000));

    let late = outlook(&database, date(2026, 12, 4), ReportScope::Account(second));
    assert_eq!(late.late_salary.map(|late| late.without), Some(None));
    let both = outlook(&database, SATURDAY, ReportScope::All);
    assert_eq!(both.periods[1].expected_end, eur(-27_000 + 50_000));
}

#[test]
fn calendar_months_have_no_salary_row_but_its_series() {
    let mut database = example(SATURDAY);
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    let outlook = outlook(&database, SATURDAY, ReportScope::Account(GIRO));
    check(&outlook, SATURDAY);
    let [current, next] = outlook.periods;
    assert_eq!((current.start, current.end), (date(2026, 11, 1), date(2026, 11, 30)));
    assert_eq!((next.start, next.end), (date(2026, 12, 1), date(2026, 12, 31)));
    assert!(outlook.payments.iter().all(|payment| payment.source != ExpectedSource::Salary));
    let salaries: Vec<Date> =
        outlook.payments.iter().filter(|payment| !payment.amount.is_negative()).map(|payment| payment.date).collect();
    assert_eq!(salaries, [date(2026, 11, 30), date(2026, 12, 30)]);

    database.set_period_mode(PeriodMode::FixedDay(15)).unwrap();
    let fixed = super::super::planned::tests::outlook(&database, SATURDAY, ReportScope::Account(GIRO));
    check(&fixed, SATURDAY);
    assert_eq!((fixed.periods[0].end, fixed.periods[1].end), (SATURDAY, date(2026, 12, 14)));
}

#[test]
fn the_turn_of_the_year_and_the_ends_of_months() {
    let mut database = world();
    for (today, current, next) in [
        (date(2026, 12, 31), date(2026, 12, 31), date(2027, 1, 31)),
        (date(2027, 1, 31), date(2027, 1, 31), date(2027, 2, 28)),
        (date(2028, 1, 1), date(2028, 1, 31), date(2028, 2, 29)),
    ] {
        let outlook = outlook(&database, today, ReportScope::All);
        check(&outlook, today);
        assert_eq!((outlook.periods[0].end, outlook.periods[1].end), (current, next));
    }
    database.set_period_mode(PeriodMode::FixedDay(28)).unwrap();
    let outlook = outlook(&database, date(2026, 12, 28), ReportScope::All);
    check(&outlook, date(2026, 12, 28));
    assert_eq!((outlook.periods[1].start, outlook.periods[1].end), (date(2027, 1, 28), date(2027, 2, 27)));
}

#[test]
fn without_three_complete_periods_only_payments_count() {
    let mut database = world();
    let next = date(2026, 12, 10);
    let transfer = scheduled(payment("Vermieter", LANDLORD, 95_000), next);
    store(&mut database, GIRO, HeldItems::ScheduledTransfers(vec![transfer]), at(TODAY, 6));
    let mut young = database.clone();
    young.transactions.retain(|_| false);
    let outlook = outlook(&young, TODAY, ReportScope::All);
    check(&outlook, TODAY);
    assert_eq!((outlook.everyday_from, outlook.per_day), (None, None));
    assert_eq!(outlook.periods[0].lowest.balance, eur(200_000));
    assert_eq!(outlook.periods[1].lowest, LowPoint { date: next, balance: eur(105_000), below_zero_from: None });
}

#[test]
fn an_entry_the_bank_dates_into_the_next_period_counts_on_its_day() {
    let mut database = world();
    let day = date(2026, 12, 7);
    let ahead = tx("Vermieter", Some(LANDLORD), -20_000, day);
    add(&mut database, Transaction { status: BookingStatus::Pending, ..ahead.clone() });
    // A booked one is in the balance the bank gives.
    add(&mut database, Transaction { amount: eur(-7_000), ..ahead.clone() });
    // Beyond the next period.
    let later = Transaction { booking_date: date(2027, 1, 1), ..ahead };
    add(&mut database, Transaction { status: BookingStatus::Pending, ..later });
    let outlook = outlook(&database, TODAY, ReportScope::Account(GIRO));
    check(&outlook, TODAY);
    let days: Vec<(Date, Money)> = outlook.payments.iter().map(|payment| (payment.date, payment.amount)).collect();
    assert_eq!(days, [(day, eur(-20_000))]);
    assert_eq!(outlook.payments[0].source, ExpectedSource::Entry { transaction: 2 });
    assert_eq!(on(&outlook, date(2026, 12, 6)), eur(200_000));
}

#[test]
fn a_pending_entry_far_ahead_is_a_payment_of_its_series() {
    let today = date(2026, 11, 2);
    let mut database = world();
    for month in 3..=11 {
        add(&mut database, tx("Vermieter", Some(LANDLORD), -95_000, date(2026, month, 1)));
    }
    let count = |database: &Database| {
        let outlook = outlook(database, today, ReportScope::Account(GIRO));
        outlook.payments.iter().filter(|payment| payment.date > date(2026, 12, 15)).count()
    };
    add(&mut database, tx("Vermieter", Some(LANDLORD), -95_000, date(2026, 12, 1)));
    for month in 3..=11 {
        add(&mut database, tx("Garage", None, -5_000, date(2026, month, 28)));
    }
    assert_eq!(count(&database), 1, "the garage on 28 December");
    let ahead = tx("Garage", None, -5_000, date(2026, 12, 28));
    add(&mut database, Transaction { status: BookingStatus::Pending, ..ahead });
    assert_eq!(count(&database), 1, "it is this entry");
}

#[test]
fn a_shortage_ends_below_zero_from_its_first_day() {
    let balances = [(1, 5), (2, -1), (3, 4), (4, -9), (5, -9)].map(|(day, minor)| (date(2026, 12, day), eur(minor)));
    let point = lowest(balances.into_iter()).unwrap();
    assert_eq!(point, LowPoint { date: date(2026, 12, 4), balance: eur(-9), below_zero_from: Some(date(2026, 12, 2)) });
    assert_eq!(lowest(std::iter::empty()), None);
    let zero = lowest([(date(2026, 12, 1), eur(0))].into_iter()).unwrap();
    assert_eq!(zero.below_zero_from, None);
}

#[test]
fn nothing_to_spend_from_has_no_outlook_and_a_card_no_amount_per_day() {
    let mut database = world();
    let analysis = Analysis::build(&database, TODAY);
    assert_eq!(analysis.outlook(ReportScope::Account(SAVINGS)).unwrap(), None);
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(-5_000));
    let outlook = outlook(&database, TODAY, ReportScope::Account(card));
    assert_eq!((outlook.days[0].expected, outlook.per_day), (eur(-5_000), None));
    assert_eq!(outlook.periods[0].lowest.below_zero_from, Some(TODAY));
}

#[test]
fn sums_beyond_every_amount_are_an_error() {
    let mut database = world();
    database.account_mut(GIRO).unwrap().balance = Money::from_minor(i64::MIN + 5, Currency::EUR);
    let transfer = scheduled(payment("Vermieter", LANDLORD, 95_000), date(2026, 12, 1));
    store(&mut database, GIRO, HeldItems::ScheduledTransfers(vec![transfer]), at(TODAY, 6));
    assert!(Analysis::build(&database, TODAY).outlook(ReportScope::All).is_err());
}
