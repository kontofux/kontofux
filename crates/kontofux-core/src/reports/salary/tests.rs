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

// Salary detection and salary periods, through `Analysis` on synthetic
// histories with an injected day.

use super::*;
use crate::reports::{Analysis, PeriodMode, PeriodStart, ReportScope};
use crate::BookingStatus;
use crate::{AccountType, Database};

const LAST_BANKING_DAY: PayDay = PayDay::DayOfMonth { day: 31, shift: Shift::Earlier };

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A valid German IBAN for account number `account`.
fn iban(account: u64) -> String {
    let bban = format!("50010517{account:010}");
    let remainder = format!("{bban}131400").bytes().fold(0u64, |r, b| (r * 10 + u64::from(b - b'0')) % 97);
    format!("DE{:02}{bban}", 98 - remainder)
}

/// The default categories and a checking account (id 1).
fn database() -> Database {
    let mut database = Database::empty();
    let giro = database.add_account("Daily", "Giro".to_string(), AccountType::Checking, eur(0));
    database.account_mut(giro).unwrap().iban = Some(iban(1));
    database
}

fn payment(payer: &str, payer_iban: Option<String>, purpose: &str, minor: i64, date: Date) -> Transaction {
    Transaction {
        account_id: 1,
        counterparty: payer.to_string(),
        counterparty_iban: payer_iban,
        purpose: purpose.to_string(),
        amount: eur(minor),
        booking_date: date,
        ..Transaction::default()
    }
}

fn add(database: &mut Database, tx: Transaction) -> u64 {
    database.add_transaction(tx.account_id, tx).unwrap()
}

/// `rule`'s dates in `count` months from `year`/`month` on.
fn pay_days(rule: PayDay, year: i32, month: u32, count: i64) -> Vec<Date> {
    (0..count)
        .map(|k| {
            let (year, month) = add_months(i64::from(year), month, k);
            rule.date_in(year as i32, month)
        })
        .collect()
}

/// ACME's salary ("Gehalt") on `dates`.
fn add_salaries(database: &mut Database, dates: &[Date], minor: i64) {
    for &day in dates {
        add(database, payment("ACME Software GmbH", Some(iban(900)), "Gehalt", minor, day));
    }
}

fn starts(analysis: &Analysis) -> Vec<(Date, PeriodStart)> {
    analysis.periods(ReportScope::All).iter().map(|p| (p.start, p.start_kind)).collect()
}

fn anchor(analysis: &Analysis) -> &SalaryCandidate {
    analysis.salary().anchor_candidate().expect("a salary anchors the periods")
}

fn arrived(analysis: &Analysis, day: Date) -> bool {
    analysis
        .periods(ReportScope::All)
        .iter()
        .any(|p| p.start == day && matches!(p.start_kind, PeriodStart::SalaryArrived { .. }))
}

#[test]
fn pay_days_move_off_weekends_and_holidays() {
    for (rule, year, month, expected) in [
        (LAST_BANKING_DAY, 2026, 5, date(2026, 5, 29)),
        (LAST_BANKING_DAY, 2026, 1, date(2026, 1, 30)),
        (LAST_BANKING_DAY, 2026, 2, date(2026, 2, 27)),
        (LAST_BANKING_DAY, 2024, 2, date(2024, 2, 29)),
        (LAST_BANKING_DAY, 2025, 12, date(2025, 12, 31)),
        // 1 May 2026 is a Friday and a holiday.
        (PayDay::DayOfMonth { day: 1, shift: Shift::Later }, 2026, 5, date(2026, 5, 4)),
        (PayDay::DayOfMonth { day: 1, shift: Shift::Earlier }, 2026, 5, date(2026, 4, 30)),
        (PayDay::DayOfMonth { day: 1, shift: Shift::Later }, 2026, 1, date(2026, 1, 2)),
        // Christmas.
        (PayDay::DayOfMonth { day: 25, shift: Shift::Earlier }, 2026, 12, date(2026, 12, 24)),
        (PayDay::DayOfMonth { day: 26, shift: Shift::Later }, 2026, 12, date(2026, 12, 28)),
        // Good Friday 3 April and Easter Monday 6 April 2026.
        (PayDay::DayOfMonth { day: 3, shift: Shift::Earlier }, 2026, 4, date(2026, 4, 2)),
        (PayDay::DayOfMonth { day: 6, shift: Shift::Later }, 2026, 4, date(2026, 4, 7)),
        (PayDay::DayOfMonth { day: 31, shift: Shift::Later }, 2026, 4, date(2026, 4, 30)),
        (PayDay::BusinessDayFromStart(1), 2026, 5, date(2026, 5, 4)),
        (PayDay::BusinessDayFromStart(2), 2026, 5, date(2026, 5, 5)),
        (PayDay::BusinessDayBeforeEnd(1), 2026, 5, date(2026, 5, 29)),
        (PayDay::BusinessDayBeforeEnd(2), 2026, 5, date(2026, 5, 28)),
        (PayDay::Approximate { median_day: 31 }, 2026, 2, date(2026, 2, 28)),
    ] {
        assert_eq!(rule.date_in(year, month), expected, "{rule:?} {year}-{month}");
    }
}

#[test]
fn the_next_and_previous_pay_day_skip_an_early_payment() {
    assert_eq!(LAST_BANKING_DAY.next_after(date(2026, 1, 30)), date(2026, 2, 27));
    // December's salary came early: January's is next.
    assert_eq!(LAST_BANKING_DAY.next_after(date(2025, 12, 18)), date(2026, 1, 30));
    assert_eq!(LAST_BANKING_DAY.previous_before(date(2026, 1, 30)), date(2025, 12, 31));
    assert_eq!(LAST_BANKING_DAY.previous_before(date(2026, 1, 2)), date(2025, 11, 28));
    // Clamped at the ends of the calendar instead of failing.
    assert_eq!(LAST_BANKING_DAY.next_after(Date::MAX), Date::MAX);
    let _ = LAST_BANKING_DAY.previous_before(Date::MIN);
}

#[test]
fn rules_are_fitted_to_the_dates() {
    let fit = |rule: PayDay| fit_pay_day(&pay_days(rule, 2025, 11, 12));
    assert_eq!(fit(LAST_BANKING_DAY), Some(LAST_BANKING_DAY));
    let fifteenth = PayDay::DayOfMonth { day: 15, shift: Shift::Earlier };
    assert_eq!(fit(fifteenth), Some(fifteenth));
    assert_eq!(fit(PayDay::BusinessDayFromStart(1)), Some(PayDay::BusinessDayFromStart(1)));
    assert_eq!(fit(PayDay::BusinessDayFromStart(3)), Some(PayDay::BusinessDayFromStart(3)));
    let later = PayDay::DayOfMonth { day: 10, shift: Shift::Later };
    assert_eq!(fit(later), Some(later));

    // No rule: around the median day.
    let scattered = [date(2026, 1, 12), date(2026, 2, 19), date(2026, 3, 14), date(2026, 4, 22), date(2026, 5, 16)];
    assert_eq!(fit_pay_day(&scattered), Some(PayDay::Approximate { median_day: 16 }));
    // Around the turn of the month the median wraps.
    let around_the_turn = [date(2026, 1, 29), date(2026, 3, 2), date(2026, 3, 30), date(2026, 5, 1), date(2026, 5, 27)];
    assert_eq!(median_day(&around_the_turn), 30, "1 and 2 count as 32 and 33");
    assert_eq!(median_day(&scattered), 16);
    assert_eq!(fit_pay_day(&[]), None);
}

#[test]
fn payer_keys_ignore_legal_forms_case_and_spacing() {
    let key = PayerKey::new(Some(&iban(900).to_lowercase()), "ACME Software GmbH & Co. KG").unwrap();
    assert_eq!(key, PayerKey { iban: Some(iban(900)), name: "acme software".to_string() });
    assert!(key.is_canonical());
    assert_eq!(PayerKey::new(None, "Müller e.V.").unwrap().name, "mueller");
    assert_eq!(PayerKey::new(None, "GmbH").unwrap().name, "gmbh", "only a legal form stays");
    assert_eq!(PayerKey::new(Some("DE00 1234"), "  ").map(|k| k.iban), None);
    assert_eq!(PayerKey::new(Some("not an iban"), "ACME").unwrap().iban, None);
    assert!(!PayerKey { iban: None, name: "ACME GmbH".to_string() }.is_canonical());
    assert!(!PayerKey { iban: None, name: String::new() }.is_canonical());
    assert!(!PayerKey { iban: Some("de12".to_string()), name: "acme".to_string() }.is_canonical());
}

#[test]
fn the_last_banking_day_over_two_years() {
    let mut database = database();
    let dates = pay_days(LAST_BANKING_DAY, 2024, 11, 24);
    add_salaries(&mut database, &dates, 312_000);
    let today = date(2026, 11, 17);

    let analysis = Analysis::build(&database, today);

    let salary = anchor(&analysis);
    assert_eq!(salary.pay_day, LAST_BANKING_DAY);
    assert_eq!(salary.name, "ACME Software GmbH");
    assert_eq!(salary.typical_amount, eur(312_000));
    assert!(salary.regular && salary.stable && salary.active && salary.eligible);
    assert!(!analysis.salary().anchor.as_ref().unwrap().confirmed);
    for day in &dates {
        assert!(arrived(&analysis, *day), "{day}");
    }
    let current = analysis.periods(ReportScope::All).last().unwrap();
    assert_eq!(current.start, date(2026, 10, 30), "31 October 2026 is a Saturday");
    assert_eq!(current.end, date(2026, 11, 29));
    assert_eq!(current.label_month, crate::reports::Month { year: 2026, month: 11 });
    assert_eq!(
        analysis.next_salary(ReportScope::All),
        Some(crate::reports::NextSalary { expected: date(2026, 11, 30), overdue: false })
    );
    for pair in analysis.periods(ReportScope::All).windows(2) {
        assert_eq!(pair[0].end.add_days(1), pair[1].start);
    }
}

#[test]
fn a_salary_on_the_fifteenth_moved_earlier() {
    let mut database = database();
    let rule = PayDay::DayOfMonth { day: 15, shift: Shift::Earlier };
    let dates = pay_days(rule, 2025, 9, 14);
    assert!(dates.contains(&date(2025, 11, 14)), "15 November 2025 is a Saturday");
    add_salaries(&mut database, &dates, 250_000);

    let analysis = Analysis::build(&database, date(2026, 11, 3));

    assert_eq!(anchor(&analysis).pay_day, rule);
    assert_eq!(analysis.periods(ReportScope::All).last().unwrap().start, date(2026, 10, 15));
    assert_eq!(
        analysis.next_salary(ReportScope::All).unwrap().expected,
        date(2026, 11, 13),
        "15 November 2026 is a Sunday"
    );
}

#[test]
fn a_pension_on_the_first_banking_day() {
    let mut database = database();
    for day in pay_days(PayDay::BusinessDayFromStart(1), 2025, 11, 13) {
        let tx = Transaction {
            purpose_code: Some("PENS".to_string()),
            ..payment("Deutsche Rentenversicherung Bund", Some(iban(700)), "Rente 123456", 141_000, day)
        };
        add(&mut database, tx);
    }

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert_eq!(anchor(&analysis).pay_day, PayDay::BusinessDayFromStart(1));
    assert_eq!(
        analysis.periods(ReportScope::All).last().unwrap().start,
        date(2026, 11, 2),
        "1 November 2026 is a Sunday"
    );
}

#[test]
fn an_early_december_salary_starts_its_period() {
    let mut database = database();
    let mut dates = pay_days(LAST_BANKING_DAY, 2025, 6, 17);
    let december = dates.iter().position(|d| *d == date(2025, 12, 31)).unwrap();
    dates[december] = date(2025, 12, 18);
    add_salaries(&mut database, &dates, 300_000);

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert_eq!(anchor(&analysis).pay_day, LAST_BANKING_DAY);
    let index = analysis.period_containing(ReportScope::All, date(2025, 12, 20)).unwrap();
    let period = analysis.periods(ReportScope::All)[index];
    assert_eq!((period.start, period.end), (date(2025, 12, 18), date(2026, 1, 29)));
    assert!(matches!(period.start_kind, PeriodStart::SalaryArrived { .. }));
    assert_eq!(period.label_month, crate::reports::Month { year: 2026, month: 1 }, "29 January days, 14 December");
}

#[test]
fn a_late_salary_keeps_the_period_open_until_it_is_estimated() {
    let mut database = database();
    add_salaries(&mut database, &pay_days(LAST_BANKING_DAY, 2025, 10, 12), 300_000);
    assert_eq!(pay_days(LAST_BANKING_DAY, 2025, 10, 12).last(), Some(&date(2026, 9, 30)));

    // October's salary, due on 30 October, hasn't come.
    let late = Analysis::build(&database, date(2026, 11, 3));
    let current = late.periods(ReportScope::All).last().unwrap();
    assert_eq!(current.start, date(2026, 9, 30));
    assert_eq!(current.end, date(2026, 11, 3), "open past its expected end");
    assert_eq!(
        late.next_salary(ReportScope::All),
        Some(crate::reports::NextSalary { expected: date(2026, 10, 30), overdue: true })
    );

    // 20 days after the expected date an estimated period starts there.
    let estimated = Analysis::build(&database, date(2026, 11, 19));
    let current = estimated.periods(ReportScope::All).last().unwrap();
    assert_eq!((current.start, current.start_kind), (date(2026, 10, 30), PeriodStart::Estimated));
    assert_eq!(
        estimated.next_salary(ReportScope::All),
        Some(crate::reports::NextSalary { expected: date(2026, 11, 30), overdue: false })
    );

    let day_before = Analysis::build(&database, date(2026, 11, 18));
    assert_eq!(day_before.periods(ReportScope::All).last().unwrap().start, date(2026, 9, 30));
}

#[test]
fn a_missing_month_gets_an_estimated_period() {
    let mut database = database();
    let mut dates = pay_days(LAST_BANKING_DAY, 2025, 10, 13);
    dates.retain(|d| *d != date(2026, 6, 30));
    add_salaries(&mut database, &dates, 300_000);

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert_eq!(anchor(&analysis).pay_day, LAST_BANKING_DAY);
    assert!(starts(&analysis).contains(&(date(2026, 6, 30), PeriodStart::Estimated)));
    assert!(arrived(&analysis, date(2026, 5, 29)) && arrived(&analysis, date(2026, 7, 31)));
}

#[test]
fn history_before_the_first_salary_gets_estimated_periods() {
    let mut database = database();
    add(&mut database, payment("REWE", None, "", -2_000, date(2025, 1, 5)));
    add_salaries(&mut database, &pay_days(LAST_BANKING_DAY, 2025, 6, 18), 300_000);

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    let periods = starts(&analysis);
    assert_eq!(periods[0], (date(2024, 12, 31), PeriodStart::Estimated), "the first period holds the earliest day");
    assert_eq!(&periods[1..6].iter().map(|p| p.0).collect::<Vec<_>>(), &pay_days(LAST_BANKING_DAY, 2025, 1, 5));
    assert!(periods[1..6].iter().all(|p| p.1 == PeriodStart::Estimated));
    assert!(matches!(periods[6], (day, PeriodStart::SalaryArrived { .. }) if day == date(2025, 6, 30)));
}

#[test]
fn a_pending_salary_starts_the_period() {
    let mut database = database();
    add_salaries(&mut database, &pay_days(LAST_BANKING_DAY, 2025, 10, 13), 300_000);
    // Shown by the bank for the next day, not booked yet.
    let pending = Transaction {
        status: BookingStatus::Pending,
        ..payment("ACME Software GmbH", Some(iban(900)), "Gehalt", 300_000, date(2026, 12, 1))
    };
    let id = add(&mut database, pending);

    let analysis = Analysis::build(&database, date(2026, 11, 30));

    let current = analysis.periods(ReportScope::All).last().unwrap();
    assert_eq!(current.start, date(2026, 11, 30));
    assert_eq!(current.start_kind, PeriodStart::SalaryArrived { transaction: id, pending: true });
}

#[test]
fn the_larger_of_two_regular_incomes_wins_unless_the_user_chooses() {
    let mut database = database();
    let main_days = pay_days(LAST_BANKING_DAY, 2025, 10, 13);
    add_salaries(&mut database, &main_days, 300_000);
    let side_job = PayDay::DayOfMonth { day: 15, shift: Shift::Later };
    for day in pay_days(side_job, 2025, 10, 14) {
        add(&mut database, payment("Café Lindner", Some(iban(800)), "Lohn Aushilfe", 52_000, day));
    }
    let today = date(2026, 11, 17);

    let detected = Analysis::build(&database, today);
    assert_eq!(anchor(&detected).name, "ACME Software GmbH");
    let side = detected.salary().candidates.iter().find(|c| c.name == "Café Lindner").unwrap().clone();
    assert!(side.eligible, "a salary too, just smaller");

    database.set_salary_choice(SalaryChoice::Confirmed(side.key.clone())).unwrap();
    let confirmed = Analysis::build(&database, today);
    assert_eq!(anchor(&confirmed).name, "Café Lindner");
    assert!(confirmed.salary().anchor.as_ref().unwrap().confirmed);
    assert_eq!(
        confirmed.periods(ReportScope::All).last().unwrap().start,
        date(2026, 11, 16),
        "15 November 2026 is a Sunday"
    );

    let acme = anchor(&detected).key.clone();
    database.set_salary_choice(SalaryChoice::Automatic { rejected: vec![acme] }).unwrap();
    let rejected = Analysis::build(&database, today);
    assert_eq!(anchor(&rejected).name, "Café Lindner");
    assert!(rejected.salary().candidates.iter().any(|c| c.name == "ACME Software GmbH" && c.rejected));
}

#[test]
fn an_employer_changing_banks_stays_one_payer() {
    let mut database = database();
    let dates = pay_days(LAST_BANKING_DAY, 2025, 10, 13);
    for (index, &day) in dates.iter().enumerate() {
        let (name, account) = if index < 7 { ("ACME GmbH", 900) } else { ("ACME AG", 901) };
        add(&mut database, payment(name, Some(iban(account)), "Gehalt", 300_000, day));
    }

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert_eq!(analysis.salary().candidates.len(), 1);
    let salary = anchor(&analysis);
    assert_eq!(salary.payments, 13);
    assert_eq!(salary.key, PayerKey { iban: Some(iban(901)), name: "acme".to_string() });

    // A confirmed key with the old IBAN still finds the employer.
    database.set_salary_choice(SalaryChoice::Confirmed(PayerKey::new(Some(&iban(900)), "ACME GmbH").unwrap())).unwrap();
    assert_eq!(anchor(&Analysis::build(&database, date(2026, 11, 17))).payments, 13);
}

#[test]
fn after_a_job_change_the_old_employer_starts_the_earlier_periods() {
    let mut database = database();
    for day in pay_days(LAST_BANKING_DAY, 2025, 6, 12) {
        add(&mut database, payment("Alpha GmbH", Some(iban(100)), "Gehalt", 280_000, day));
    }
    let new_job = PayDay::DayOfMonth { day: 25, shift: Shift::Earlier };
    for day in pay_days(new_job, 2026, 6, 5) {
        add(&mut database, payment("Beta AG", Some(iban(200)), "Gehalt", 330_000, day));
    }

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    let salary = anchor(&analysis);
    assert_eq!(salary.name, "Beta AG");
    assert_eq!(salary.pay_day, new_job);
    assert!(arrived(&analysis, date(2026, 5, 29)), "Alpha's last salary");
    assert!(arrived(&analysis, date(2025, 6, 30)), "Alpha's first salary");
    assert!(arrived(&analysis, date(2026, 6, 25)), "Beta's first salary");
    assert_eq!(
        analysis.periods(ReportScope::All).last().unwrap().start,
        date(2026, 10, 23),
        "25 October 2026 is a Sunday"
    );
}

#[test]
fn bonuses_and_raises_dont_start_periods() {
    let mut database = database();
    let dates = pay_days(LAST_BANKING_DAY, 2025, 10, 13);
    for (index, &day) in dates.iter().enumerate() {
        let amount = if index < 6 { 300_000 } else { 330_000 };
        add(&mut database, payment("ACME GmbH", Some(iban(900)), "Gehalt", amount, day));
        if day.month() == 11 {
            // A 13th salary on the same day.
            add(&mut database, payment("ACME GmbH", Some(iban(900)), "Weihnachtsgeld", 300_000, day));
        }
    }
    // Holiday pay mid-June, and a correction a week after a salary.
    add(&mut database, payment("ACME GmbH", Some(iban(900)), "Urlaubsgeld", 200_000, date(2026, 6, 15)));
    add(&mut database, payment("ACME GmbH", Some(iban(900)), "Korrektur", 4_000, date(2026, 3, 7)));

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    let salary = anchor(&analysis);
    assert_eq!(salary.typical_amount, eur(330_000));
    assert_eq!(salary.pay_day, LAST_BANKING_DAY);
    for (start, kind) in starts(&analysis) {
        if matches!(kind, PeriodStart::SalaryArrived { .. }) {
            assert!(dates.contains(&start), "{start} isn't a regular salary");
        }
    }
}

#[test]
fn kindergeld_and_other_regular_incomes_never_anchor() {
    let today = date(2026, 11, 17);
    let days = pay_days(PayDay::DayOfMonth { day: 5, shift: Shift::Later }, 2025, 10, 13);
    for (payer, purpose, code) in [
        ("Bundesagentur für Arbeit - Familienkasse", "KG-Nr. 123FK456789 Kindergeld 11/2026", None),
        // Even should a bank give it a salary booking code.
        ("Familienkasse Bayern Nord", "Kindergeld", Some("153")),
        ("Max Muster", "Unterhalt Lisa", None),
        ("Lena Mieter", "Miete Einliegerwohnung", None),
    ] {
        let mut database = database();
        for &day in &days {
            let tx = Transaction {
                transaction_code: code.map(str::to_string),
                ..payment(payer, Some(iban(300)), purpose, 25_500, day)
            };
            add(&mut database, tx);
        }
        let analysis = Analysis::build(&database, today);
        assert_eq!(analysis.salary().anchor, None, "{payer}");
        assert!(analysis.periods(ReportScope::All).iter().all(|p| p.start_kind == PeriodStart::Calendar), "{payer}");
        assert_eq!(analysis.next_salary(ReportScope::All), None);
    }
}

#[test]
fn refunds_filed_as_spending_and_own_transfers_never_anchor() {
    let today = date(2026, 11, 17);
    let days = pay_days(LAST_BANKING_DAY, 2025, 10, 13);

    let mut database = database();
    let savings = database.add_account("Daily", "Savings".to_string(), AccountType::Checking, eur(0));
    database.account_mut(savings).unwrap().iban = Some(iban(2));
    for &day in &days {
        add(&mut database, payment("Me", Some(iban(2)), "Gehalt umbuchen", 200_000, day));
    }
    assert_eq!(Analysis::build(&database, today).salary().anchor, None, "a transfer from an own account");

    let mut database = self::database();
    let groceries = database
        .categories()
        .iter()
        .find(|c| c.builtin == Some(crate::reports::BuiltinCategory::Supermarket))
        .unwrap()
        .id;
    for &day in &days {
        let tx =
            Transaction { category_id: Some(groceries), ..payment("Gehaltsbuchhaltung", None, "Gehalt", 90_000, day) };
        add(&mut database, tx);
    }
    assert_eq!(Analysis::build(&database, today).salary().anchor, None, "the user filed it under groceries");
}

#[test]
fn without_a_salary_periods_are_calendar_months() {
    let mut database = database();
    add(&mut database, payment("REWE", None, "", -2_000, date(2026, 9, 12)));
    // Two irregular payments: no salary.
    add(&mut database, payment("Oma", None, "Geburtstag", 5_000, date(2026, 10, 2)));
    add(&mut database, payment("Oma", None, "Weihnachten", 5_000, date(2026, 10, 30)));

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert_eq!(analysis.salary().anchor, None);
    assert_eq!(
        starts(&analysis),
        [
            (date(2026, 9, 1), PeriodStart::Calendar),
            (date(2026, 10, 1), PeriodStart::Calendar),
            (date(2026, 11, 1), PeriodStart::Calendar)
        ]
    );
}

#[test]
fn a_confirmed_payer_anchors_even_with_one_payment_and_a_missing_one_is_reported() {
    let mut database = database();
    add(&mut database, payment("REWE", None, "", -2_000, date(2026, 8, 3)));
    add(&mut database, payment("New Employer GmbH", Some(iban(400)), "Abschlag", 150_000, date(2026, 10, 30)));
    let key = PayerKey::new(Some(&iban(400)), "New Employer GmbH").unwrap();
    database.set_salary_choice(SalaryChoice::Confirmed(key)).unwrap();

    let analysis = Analysis::build(&database, date(2026, 11, 17));
    assert_eq!(anchor(&analysis).name, "New Employer GmbH");
    assert!(arrived(&analysis, date(2026, 10, 30)));

    database.set_salary_choice(SalaryChoice::Confirmed(PayerKey::new(None, "Gone GmbH").unwrap())).unwrap();
    let missing = Analysis::build(&database, date(2026, 11, 17));
    assert!(missing.salary().confirmed_missing);
    assert_eq!(missing.salary().anchor, None);
    assert_eq!(missing.periods(ReportScope::All).last().unwrap().start_kind, PeriodStart::Calendar);
}

#[test]
fn other_modes_ignore_the_salary() {
    let mut database = database();
    add_salaries(&mut database, &pay_days(LAST_BANKING_DAY, 2025, 10, 13), 300_000);
    database.set_period_mode(PeriodMode::FixedDay(10)).unwrap();

    let analysis = Analysis::build(&database, date(2026, 11, 17));

    assert!(analysis.salary().anchor.is_some(), "still detected, to be chosen");
    assert_eq!(analysis.next_salary(ReportScope::All), None);
    let current = analysis.periods(ReportScope::All).last().unwrap();
    assert_eq!(
        (current.start, current.end, current.start_kind),
        (date(2026, 11, 10), date(2026, 12, 9), PeriodStart::FixedDay)
    );
}

#[test]
fn the_salary_choice_is_validated() {
    let mut database = database();
    let acme = PayerKey::new(Some(&iban(900)), "ACME").unwrap();
    let invalid = PayerKey { iban: None, name: "ACME GmbH".to_string() };
    assert_eq!(
        database.set_salary_choice(SalaryChoice::Confirmed(invalid.clone())),
        Err(crate::reports::ReportDataError::InvalidPayer)
    );
    assert_eq!(
        database.set_salary_choice(SalaryChoice::Automatic { rejected: vec![acme.clone(), invalid] }),
        Err(crate::reports::ReportDataError::InvalidPayer)
    );
    assert_eq!(database.report_settings().salary, SalaryChoice::default(), "nothing changed");

    database.set_salary_choice(SalaryChoice::Automatic { rejected: vec![acme.clone(), acme.clone()] }).unwrap();
    assert_eq!(database.report_settings().salary, SalaryChoice::Automatic { rejected: vec![acme] });

    let many = (0..=MAX_REJECTED_PAYERS as u64).map(|i| PayerKey::new(Some(&iban(i)), "").unwrap()).collect();
    assert_eq!(
        database.set_salary_choice(SalaryChoice::Automatic { rejected: many }),
        Err(crate::reports::ReportDataError::TooManyRejectedPayers)
    );
}

#[test]
fn the_demo_salary_is_found() {
    let today = date(2026, 11, 17);
    let database = Database::seeded(today);

    let analysis = Analysis::build(&database, today);

    let salary = anchor(&analysis);
    assert_eq!(salary.name, "ACME Software GmbH");
    assert_eq!(salary.pay_day, LAST_BANKING_DAY);
    assert_eq!(analysis.periods(ReportScope::All).last().unwrap().start, date(2026, 10, 30));
}

// Adversarial histories: whatever the income looks like, periods stay
// consistent and only a real salary starts them.

/// Deterministic pseudo-random numbers (an LCG), for scattered histories.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Everyday spending on every 3rd day from `from` to `to`.
fn add_spending(database: &mut Database, from: Date, to: Date) {
    let mut day = from;
    while day <= to {
        add(database, payment("REWE Markt", None, "Kartenzahlung", -4_250, day));
        day = day.add_days(3);
    }
}

/// What must hold for any history: periods ordered, contiguous, never
/// empty, the last holding today, the first the earliest transaction;
/// every salary start a real transaction of that day (a pending one at
/// most today), no estimated start within 20 days of a salary, and the
/// same result when built again.
fn assert_consistent(database: &Database, today: Date) -> Analysis {
    let analysis = Analysis::build(database, today);
    let periods = analysis.periods(ReportScope::All);
    assert!(!periods.is_empty());
    for period in periods {
        assert!(period.start <= period.end, "{period:?}");
    }
    for pair in periods.windows(2) {
        assert_eq!(pair[0].end.add_days(1), pair[1].start, "{pair:?}");
    }
    assert!(periods.last().unwrap().contains(today), "{:?}", periods.last());
    if let Some(earliest) = database.transactions.iter().map(|t| t.booking_date).min() {
        if periods.len() < crate::reports::MAX_PERIODS {
            assert!(periods[0].start <= earliest.min(today), "{:?} vs {earliest}", periods[0]);
        }
        for tx in &database.transactions {
            // Later entries count today.
            assert!(
                analysis.period_containing(ReportScope::All, tx.booking_date.min(today)).is_some(),
                "{}",
                tx.booking_date
            );
        }
    }
    let salaries: Vec<Date> = periods
        .iter()
        .filter_map(|p| match p.start_kind {
            PeriodStart::SalaryArrived { transaction, pending } => {
                let tx = database.transactions.iter().find(|t| t.id == transaction).unwrap();
                assert_eq!(pending, !tx.status.is_booked());
                assert_eq!(p.start, tx.booking_date.min(today));
                assert!(tx.amount.minor() > 0);
                Some(p.start)
            }
            _ => None,
        })
        .collect();
    for period in periods.iter().filter(|p| p.start_kind == PeriodStart::Estimated) {
        for &salary in &salaries {
            assert!(salary.days_until(period.start).abs() >= 20, "estimated {} next to salary {salary}", period.start);
        }
    }
    let again = Analysis::build(database, today);
    assert_eq!(again.periods(ReportScope::All), periods);
    assert_eq!(again.salary(), analysis.salary());
    assert_eq!(again.next_salary(ReportScope::All), analysis.next_salary(ReportScope::All));
    analysis
}

/// `rule`'s dates over `count` months with every December salary
/// paid on the 12th instead.
fn with_early_decembers(rule: PayDay, year: i32, month: u32, count: i64) -> Vec<Date> {
    pay_days(rule, year, month, count)
        .into_iter()
        .map(|d| if d.month() == 12 { date(d.year(), 12, 12) } else { d })
        .collect()
}

#[test]
fn an_early_december_salary_lasts_until_january_s() {
    let mut database = database();
    let dates = with_early_decembers(LAST_BANKING_DAY, 2025, 9, 5);
    assert_eq!(dates[3..], [date(2025, 12, 12), date(2026, 1, 30)]);
    add_salaries(&mut database, &dates[..4], 300_000);
    add_spending(&mut database, date(2025, 9, 1), date(2026, 2, 10));

    // Before January's salary: December's period stays open, no salary
    // is expected on 31 December.
    for today in [date(2025, 12, 31), date(2026, 1, 20), date(2026, 1, 29)] {
        let analysis = assert_consistent(&database, today);
        let current = analysis.periods(ReportScope::All).last().unwrap();
        assert_eq!(current.start, date(2025, 12, 12), "{today}");
        assert_eq!(analysis.next_salary(ReportScope::All).unwrap().expected, date(2026, 1, 30), "{today}");
    }

    // And after it, too.
    add_salaries(&mut database, &dates[4..], 300_000);
    let analysis = assert_consistent(&database, date(2026, 2, 10));
    assert!(anchor(&analysis).regular, "the short and the long gap are two months");
    let december =
        analysis.periods(ReportScope::All)[analysis.period_containing(ReportScope::All, date(2025, 12, 20)).unwrap()];
    assert_eq!((december.start, december.end), (date(2025, 12, 12), date(2026, 1, 29)));
}

#[test]
fn early_decembers_every_year_keep_the_salary_regular() {
    let mut database = database();
    add_salaries(&mut database, &with_early_decembers(LAST_BANKING_DAY, 2025, 8, 18), 300_000);
    add_spending(&mut database, date(2025, 8, 1), date(2027, 2, 10));

    let analysis = assert_consistent(&database, date(2027, 2, 10));

    let salary = anchor(&analysis);
    assert!(salary.regular && salary.eligible);
    assert_eq!(salary.pay_day, LAST_BANKING_DAY);
    assert!(arrived(&analysis, date(2025, 12, 12)) && arrived(&analysis, date(2026, 12, 12)));
    assert!(!starts(&analysis).iter().any(|s| s.1 == PeriodStart::Estimated && s.0 > date(2025, 8, 29)));
}

#[test]
fn a_salary_drifting_between_the_27th_and_the_31st() {
    let mut database = database();
    let mut random = Lcg(7);
    let mut dates = Vec::new();
    for k in 0..16 {
        let (year, month) = add_months(2025, 8, k);
        let day = month_day(year, month, 27 + random.below(5) as u32);
        dates.push(banking_day_on_or_before(day));
    }
    add_salaries(&mut database, &dates, 280_000);
    add_spending(&mut database, date(2025, 8, 1), date(2026, 12, 20));
    let today = date(2026, 12, 20);

    let analysis = assert_consistent(&database, today);

    for day in &dates {
        assert!(arrived(&analysis, *day), "{day}");
    }
    assert!(!starts(&analysis).iter().any(|s| s.1 == PeriodStart::Estimated && s.0 > dates[0]));
    assert_eq!(analysis.periods(ReportScope::All).last().unwrap().start, *dates.last().unwrap());
}

#[test]
fn salaries_twice_in_one_month() {
    // November's salary on 1 December (paid on the first, moved later),
    // December's early on the 18th, then January's.
    let mut database = database();
    let rule = PayDay::DayOfMonth { day: 1, shift: Shift::Later };
    let mut dates = pay_days(rule, 2025, 6, 13);
    dates.retain(|d| *d != date(2026, 1, 2));
    dates.push(date(2025, 12, 18));
    dates.sort();
    add_salaries(&mut database, &dates, 300_000);
    add_spending(&mut database, date(2025, 6, 1), date(2026, 6, 10));

    let analysis = assert_consistent(&database, date(2026, 6, 10));

    assert!(anchor(&analysis).eligible);
    for day in &dates {
        assert!(arrived(&analysis, *day), "{day}");
    }
}

#[test]
fn unpaid_leave_months_get_estimated_periods() {
    let mut database = database();
    let mut dates = pay_days(LAST_BANKING_DAY, 2025, 6, 18);
    dates.retain(|d| !(date(2026, 3, 1)..date(2026, 5, 1)).contains(d));
    add_salaries(&mut database, &dates, 300_000);
    add_spending(&mut database, date(2025, 6, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));

    assert!(starts(&analysis).contains(&(date(2026, 3, 31), PeriodStart::Estimated)));
    assert!(starts(&analysis).contains(&(date(2026, 4, 30), PeriodStart::Estimated)));
    assert!(arrived(&analysis, date(2026, 2, 27)) && arrived(&analysis, date(2026, 5, 29)));
}

#[test]
fn two_part_time_jobs_one_anchors() {
    let mut database = database();
    for day in pay_days(LAST_BANKING_DAY, 2025, 9, 15) {
        add(&mut database, payment("Bäckerei Krause", Some(iban(501)), "Lohn", 120_000, day));
    }
    for day in pay_days(PayDay::DayOfMonth { day: 15, shift: Shift::Earlier }, 2025, 9, 15) {
        add(&mut database, payment("Pflegedienst Sonne gGmbH", Some(iban(502)), "Gehalt", 125_000, day));
    }
    add_spending(&mut database, date(2025, 9, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));

    let salary = anchor(&analysis).clone();
    assert_eq!(salary.name, "Pflegedienst Sonne gGmbH", "the larger one");
    let others = starts(&analysis)
        .iter()
        .filter(|(day, kind)| matches!(kind, PeriodStart::SalaryArrived { .. }) && day.day() >= 27)
        .count();
    assert_eq!(others, 0, "the other job's pay doesn't start periods");
}

#[test]
fn a_freelancer_s_irregular_payouts_get_calendar_months() {
    // Payouts at random days and of random amounts, from five clients
    // or all through one payment platform (one payer).
    let clients = ["Kunde Alpha GmbH", "Beta AG", "Gamma UG", "Delta KG", "Epsilon"];
    let today = date(2026, 11, 17);
    let mut anchored = 0;
    for seed in 0..150 {
        for platform in [false, true] {
            let mut database = database();
            let mut random = Lcg(seed);
            let mut day = date(2025, 5, 3);
            while day < date(2026, 11, 10) {
                let client = random.below(clients.len() as u64);
                let amount = 50_000 + random.below(400_000) as i64;
                let tx = if platform {
                    payment("Stripe Payments Europe", Some(iban(650)), "Payout", amount, day)
                } else {
                    payment(clients[client as usize], Some(iban(600 + client)), "Rechnung", amount, day)
                };
                add(&mut database, tx);
                day = day.add_days(5 + random.below(40) as i64);
            }
            add_spending(&mut database, date(2025, 5, 1), today);

            let analysis = assert_consistent(&database, today);

            if analysis.salary().anchor.is_some() {
                anchored += 1;
            } else {
                assert!(analysis.periods(ReportScope::All).iter().all(|p| p.start_kind == PeriodStart::Calendar));
            }
        }
    }
    // Noise can look like a salary by chance (here once: nine payouts
    // around the 8th within a year); it must stay that rare.
    assert!(anchored <= 1, "{anchored} of 300 random histories anchored periods");
}

#[test]
fn one_off_income_and_rent_from_a_tenant_dont_start_periods() {
    let mut database = database();
    let dates = pay_days(LAST_BANKING_DAY, 2025, 6, 17);
    add_salaries(&mut database, &dates, 300_000);
    add(
        &mut database,
        payment("Finanzamt Köln-Mitte", Some(iban(11)), "Steuererstattung 2025", 410_000, date(2026, 7, 14)),
    );
    add(&mut database, payment("Jan Käufer", Some(iban(12)), "Kaufpreis VW Golf", 1_250_000, date(2026, 4, 9)));
    for day in pay_days(PayDay::DayOfMonth { day: 3, shift: Shift::Later }, 2025, 6, 18) {
        add(&mut database, payment("Lena Mieterin", Some(iban(13)), "Miete Whg. 2 OG", 95_000, day));
    }
    add_spending(&mut database, date(2025, 6, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));

    assert_eq!(anchor(&analysis).name, "ACME Software GmbH");
    for (start, kind) in starts(&analysis) {
        if matches!(kind, PeriodStart::SalaryArrived { .. }) {
            assert!(dates.contains(&start), "{start}");
        }
    }

    // Rent alone never anchors.
    let mut database = self::database();
    for day in pay_days(PayDay::DayOfMonth { day: 3, shift: Shift::Later }, 2025, 6, 18) {
        add(&mut database, payment("Lena Mieterin", Some(iban(13)), "Miete Whg. 2 OG", 95_000, day));
    }
    assert_eq!(assert_consistent(&database, date(2026, 11, 17)).salary().anchor, None);
}

#[test]
fn a_partner_s_money_from_a_joint_account() {
    let mut database = database();
    let dates = pay_days(LAST_BANKING_DAY, 2025, 6, 18);
    add_salaries(&mut database, &dates, 210_000);
    // The partner moves money from the joint account, larger than the
    // user's own salary, a few days after the partner's payday.
    for day in pay_days(PayDay::DayOfMonth { day: 3, shift: Shift::Later }, 2025, 6, 18) {
        add(&mut database, payment("Alex und Kim Muster", Some(iban(20)), "Haushaltsgeld", 250_000, day));
    }
    add_spending(&mut database, date(2025, 6, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));
    assert_eq!(anchor(&analysis).name, "ACME Software GmbH", "the user's own salary");

    // The joint account kept in Kontofux: own transfers, never income.
    let mut database = self::database();
    let joint = database.add_account("Joint", "Gemeinschaftskonto".to_string(), AccountType::Checking, eur(0));
    database.account_mut(joint).unwrap().iban = Some(iban(20));
    for day in pay_days(PayDay::DayOfMonth { day: 3, shift: Shift::Later }, 2025, 6, 18) {
        add(&mut database, payment("Alex und Kim Muster", Some(iban(20)), "Gehalt Kim", 250_000, day));
    }
    assert_eq!(assert_consistent(&database, date(2026, 11, 17)).salary().anchor, None);
}

#[test]
fn a_salary_in_another_currency_doesn_t_anchor_euro_periods() {
    let chf = Currency::new("CHF").unwrap();
    let mut database = database();
    let swiss =
        database.add_account("Swiss", "Lohnkonto".to_string(), AccountType::Checking, Money::from_minor(0, chf));
    for day in pay_days(PayDay::DayOfMonth { day: 25, shift: Shift::Earlier }, 2025, 6, 18) {
        let tx = Transaction {
            account_id: swiss,
            amount: Money::from_minor(650_000, chf),
            ..payment("Roche AG", None, "Lohn", 0, day)
        };
        add(&mut database, tx);
    }
    add_spending(&mut database, date(2025, 6, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));

    assert_eq!(analysis.salary().anchor, None, "euro is the report currency");
    let report = analysis.period_report(ReportScope::All, analysis.current_period(ReportScope::All)).unwrap().unwrap();
    assert_eq!(report.excluded_currencies, [chf]);
}

#[test]
fn a_pending_salary_dated_ahead_and_a_pension() {
    let mut database = database();
    for day in pay_days(PayDay::BusinessDayBeforeEnd(1), 2025, 6, 17) {
        let tx = Transaction {
            purpose_code: Some("PENS".to_string()),
            ..payment("Deutsche Rentenversicherung", Some(iban(700)), "Rente", 141_000, day)
        };
        add(&mut database, tx);
    }
    let pending = Transaction {
        status: BookingStatus::Pending,
        purpose_code: Some("PENS".to_string()),
        ..payment("Deutsche Rentenversicherung", Some(iban(700)), "Rente", 141_000, date(2026, 11, 30))
    };
    add(&mut database, pending);
    add_spending(&mut database, date(2025, 6, 1), date(2026, 11, 26));

    for today in [date(2026, 11, 26), date(2026, 11, 30), date(2026, 12, 3)] {
        let analysis = assert_consistent(&database, today);
        assert_eq!(
            analysis.periods(ReportScope::All).last().unwrap().start,
            today.min(date(2026, 11, 30)).max(date(2026, 11, 26)),
            "{today}"
        );
    }
}

/// Whether every one of `dates` starts a period as a salary that arrived.
fn all_arrived(analysis: &Analysis, dates: &[Date]) -> bool {
    dates.iter().all(|day| arrived(analysis, *day))
}

#[test]
fn a_long_leave_keeps_past_salary_periods_and_resuming_re_anchors() {
    let mut database = database();
    let before = pay_days(LAST_BANKING_DAY, 2024, 1, 15);
    assert_eq!(before.last(), Some(&date(2025, 3, 31)));
    add_salaries(&mut database, &before, 300_000);
    // Parental leave: Elterngeld instead, which never anchors.
    for day in pay_days(PayDay::BusinessDayFromStart(1), 2025, 5, 14) {
        add(&mut database, payment("Elterngeldstelle Köln", Some(iban(30)), "Elterngeld", 180_000, day));
    }
    add_spending(&mut database, date(2024, 1, 1), date(2026, 8, 10));

    // Over a year without salary: the past keeps its salary periods,
    // estimated ones follow the last salary.
    for today in [date(2025, 7, 1), date(2026, 5, 20)] {
        let analysis = assert_consistent(&database, today);
        let salary = anchor(&analysis);
        assert!(salary.name == "ACME Software GmbH" && !salary.active, "{today}");
        assert!(all_arrived(&analysis, &before), "{today}");
        let after: Vec<_> = starts(&analysis).into_iter().filter(|(day, _)| *day > date(2025, 3, 31)).collect();
        assert!(!after.is_empty() && after.iter().all(|(_, kind)| *kind == PeriodStart::Estimated), "{today}");
    }

    // Back at work: periods follow the salary again.
    let resumed = pay_days(LAST_BANKING_DAY, 2026, 5, 3);
    add_salaries(&mut database, &resumed, 310_000);
    let analysis = assert_consistent(&database, date(2026, 8, 10));
    assert!(anchor(&analysis).active);
    assert!(all_arrived(&analysis, &before) && all_arrived(&analysis, &resumed));
    assert_eq!(analysis.periods(ReportScope::All).last().unwrap().start, date(2026, 7, 31));
}

#[test]
fn salaries_older_than_the_detection_window_still_anchor_their_periods() {
    let mut database = database();
    let paid = pay_days(LAST_BANKING_DAY, 2022, 1, 24);
    add_salaries(&mut database, &paid, 300_000);
    add_spending(&mut database, date(2022, 1, 1), date(2026, 1, 15));

    let analysis = assert_consistent(&database, date(2026, 1, 15));

    assert!(!anchor(&analysis).active);
    assert!(all_arrived(&analysis, &paid));

    // Confirmed by the user, too.
    let key = anchor(&analysis).key.clone();
    database.set_salary_choice(SalaryChoice::Confirmed(key)).unwrap();
    let confirmed = assert_consistent(&database, date(2026, 1, 15));
    assert!(!confirmed.salary().confirmed_missing && all_arrived(&confirmed, &paid));
}

#[test]
fn a_changed_pay_day_keeps_the_salary_and_its_dates() {
    let mut database = database();
    let mut paid = pay_days(PayDay::DayOfMonth { day: 15, shift: Shift::Earlier }, 2025, 10, 7);
    paid.extend(pay_days(LAST_BANKING_DAY, 2026, 5, 6));
    add_salaries(&mut database, &paid, 300_000);
    add_spending(&mut database, date(2025, 10, 1), date(2026, 11, 17));

    let analysis = assert_consistent(&database, date(2026, 11, 17));

    assert!(anchor(&analysis).eligible);
    assert!(all_arrived(&analysis, &paid));
    assert_eq!(analysis.next_salary(ReportScope::All).unwrap().expected, date(2026, 11, 30));
}

#[test]
fn a_new_job_after_a_long_break_keeps_the_old_job_s_periods() {
    let mut database = database();
    let alpha = pay_days(LAST_BANKING_DAY, 2023, 1, 18);
    for &day in &alpha {
        add(&mut database, payment("Alpha GmbH", Some(iban(100)), "Gehalt", 280_000, day));
    }
    let beta = pay_days(PayDay::DayOfMonth { day: 25, shift: Shift::Earlier }, 2025, 10, 5);
    for &day in &beta {
        add(&mut database, payment("Beta AG", Some(iban(200)), "Gehalt", 330_000, day));
    }
    add_spending(&mut database, date(2023, 1, 1), date(2026, 2, 27));

    let analysis = assert_consistent(&database, date(2026, 2, 27));

    assert_eq!(anchor(&analysis).name, "Beta AG");
    assert!(all_arrived(&analysis, &alpha) && all_arrived(&analysis, &beta));
}

#[test]
fn entries_dated_after_the_current_period_dont_count_in_it_yet() {
    let mut database = database();
    add_salaries(&mut database, &pay_days(LAST_BANKING_DAY, 2025, 10, 13), 300_000);
    // A card payment the bank dates after the period's expected end, and
    // a standing order shown ahead.
    let hold = Transaction {
        status: BookingStatus::Pending,
        ..payment("Hotel Adler", None, "Kartenzahlung", -45_000, date(2026, 12, 3))
    };
    let hold = add(&mut database, hold);
    let rent = Transaction {
        status: BookingStatus::Pending,
        ..payment("Vermieter", None, "Miete Dezember", -95_000, date(2027, 1, 1))
    };
    let rent = add(&mut database, rent);
    let today = date(2026, 11, 17);

    let analysis = assert_consistent(&database, today);

    let current = analysis.current_period(ReportScope::All);
    assert!(analysis.periods(ReportScope::All)[current].end < date(2026, 12, 3));
    let report = analysis.period_report(ReportScope::All, current).unwrap().unwrap();
    assert_eq!((report.spending, report.pending_count), (eur(0), 0));
    let forecast = analysis.outlook(ReportScope::All).unwrap().unwrap();
    let hold = crate::reports::ExpectedSource::Entry { transaction: hold };
    assert!(forecast.payments_in(1).iter().any(|payment| payment.source == hold), "it counts on its day");
    assert_eq!(forecast.ahead.iter().map(|p| p.transaction).collect::<Vec<_>>(), [rent], "named there");
}

#[test]
fn a_thirteenth_salary_in_the_middle_of_the_month_starts_no_period() {
    let mut database = database();
    let days = pay_days(LAST_BANKING_DAY, 2026, 1, 11);
    add_salaries(&mut database, &days, 300_000);
    let extra = date(2026, 11, 14);
    add(&mut database, payment("ACME Software GmbH", Some(iban(900)), "Weihnachtsgeld", 300_000, extra));

    let analysis = Analysis::build(&database, date(2026, 12, 17));

    assert_eq!(starts(&analysis).iter().map(|&(day, _)| day).collect::<Vec<_>>(), days);
}

#[test]
fn a_13th_salary_starts_no_period_while_the_regular_one_is_still_due() {
    let mut database = database();
    let days = pay_days(LAST_BANKING_DAY, 2026, 1, 10);
    add_salaries(&mut database, &days, 300_000);
    add(&mut database, payment("ACME Software GmbH", Some(iban(900)), "Weihnachtsgeld", 300_000, date(2026, 11, 13)));

    let analysis = Analysis::build(&database, date(2026, 11, 20));

    assert_eq!(starts(&analysis).iter().map(|&(day, _)| day).collect::<Vec<_>>(), days);
    let current = analysis.periods(ReportScope::All)[analysis.current_period(ReportScope::All)];
    assert_eq!(current.start, *days.last().unwrap());
}

#[test]
fn an_early_december_salary_starts_its_period_at_once() {
    let mut database = database();
    let mut days = pay_days(LAST_BANKING_DAY, 2025, 12, 11);
    days.push(date(2026, 12, 15));
    add_salaries(&mut database, &days, 300_000);

    let analysis = Analysis::build(&database, date(2026, 12, 17));

    let current = analysis.periods(ReportScope::All)[analysis.current_period(ReportScope::All)];
    assert_eq!(current.start, date(2026, 12, 15));
}
