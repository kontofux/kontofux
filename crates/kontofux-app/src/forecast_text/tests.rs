/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::reports::{BankList, Cadence, Direction, ForecastDay, LaterBill, PayeeKey, ProjectedDay};
use kontofux_core::{Currency, StandingOrderPeriod, Timestamp};

use super::*;

pub(crate) const TODAY: Date = Date::new(2026, 11, 14).unwrap();

fn nov(day: u32) -> Date {
    Date::new(2026, 11, day).unwrap()
}

fn eur(major: i64) -> Money {
    Money::from_minor(major * 100, Currency::EUR)
}

fn expected(day: u32, major: i64, after: i64, name: &str, source: ExpectedSource) -> ExpectedPayment {
    ExpectedPayment {
        date: nov(day),
        amount: eur(major),
        name: name.to_string(),
        account: 1,
        source,
        certainty: Certainty::Expected,
        balance_after: eur(after),
    }
}

/// 900 € today, a late bill, the salary on the 16th and more to pay on the
/// 17th than there is.
pub(crate) fn outlook() -> Outlook {
    let lowest = |day, major, from: Option<u32>| LowPoint {
        date: nov(day),
        balance: eur(major),
        below_zero_from: from.map(nov),
    };
    let period = |start, end, lowest: LowPoint, last: i64, sums: (i64, i64)| OutlookPeriod {
        start: nov(start),
        end: nov(end),
        lowest,
        expected_end: eur(last),
        low_end: eur(last - 60),
        high_end: eur(last + 70),
        coming_in: eur(sums.0),
        going_out: eur(sums.1),
    };
    let day =
        |day, major| ProjectedDay { date: nov(day), expected: eur(major), low: eur(major - 60), high: eur(major + 70) };
    let key = SeriesKey { payee: PayeeKey::Name("telekom".into()), direction: Direction::Out, amount: eur(40) };
    let rent = ExpectedSource::StandingOrder { period: StandingOrderPeriod::Monthly, cycle: 1 };
    Outlook {
        balance_now: eur(900),
        actual: vec![ForecastDay { date: nov(13), balance: eur(950) }, ForecastDay { date: TODAY, balance: eur(900) }],
        periods: [
            period(1, 15, lowest(15, 350, None), 350, (0, 40)),
            period(16, 17, lowest(17, -270, Some(17)), -270, (2_800, 3_390)),
        ],
        payments: vec![
            expected(10, -40, 860, "Telekom", ExpectedSource::Recurring { key, cadence: Cadence::Monthly }),
            expected(16, 2_800, 3_120, "ACME GmbH", ExpectedSource::Salary),
            expected(17, -3_390, -270, "Vermieter", rent),
        ],
        ahead: Vec::new(),
        days: vec![day(14, 860), day(15, 350), day(16, 3_120), day(17, -270)],
        everyday_from: Some(6),
        per_day: Some(eur(23)),
        late_salary: None,
        lists: Vec::new(),
        list_missing: false,
        later_bills: Vec::new(),
    }
}

fn settings() -> Settings {
    Settings::default()
}

#[test]
fn each_period_names_its_lowest_balance_first() {
    let mut outlook = outlook();
    let shown = |outlook: &Outlook, salary_periods| -> Vec<(String, String, bool, Money)> {
        let rows = period_rows(outlook, salary_periods, TODAY, settings()).into_iter();
        rows.map(|row| (row.title, row.subtitle, row.subtitle_negative, row.balance)).collect()
    };
    let row =
        |title: &str, subtitle: &str, negative, balance| (title.to_string(), subtitle.to_string(), negative, balance);
    assert_eq!(
        shown(&outlook, true),
        [
            row("Until Your Salary", "Lowest on 15 Nov", false, eur(350)),
            row("Expected on 15 Nov", "Likely between 290,00 € and 420,00 €", false, eur(350)),
            row("Next Period", "Lowest on 17 Nov", false, eur(-270)),
            row("Expected on 17 Nov", "Likely between -330,00 € and -200,00 €", true, eur(-270)),
        ]
    );

    outlook.periods[1].lowest.below_zero_from = Some(nov(16));
    outlook.periods[0].lowest.date = TODAY;
    outlook.everyday_from = None;
    let rows = shown(&outlook, false);
    assert_eq!(rows[0], row("This Period", "Lowest today", false, eur(350)));
    assert_eq!(rows[2].1, "Lowest on 17 Nov, below zero from 16 Nov");
    assert_eq!(rows[3], row("Expected on 17 Nov", "", false, eur(-270)), "without an estimate no range");
}

#[test]
fn a_shortage_before_the_salary_is_the_worse_warning() {
    let mut outlook = outlook();
    let badge = forecast_badge(&outlook, true, TODAY, settings()).unwrap();
    assert_eq!((badge.level, badge.text.as_str()), (AlertLevel::Approaching, "Short by 270,00 € from 17 Nov"));
    assert_eq!(badge.accessible, "Expected to be short by 270,00 € in the next period, from 17 Nov");

    outlook.periods[0].lowest = LowPoint { date: nov(15), balance: eur(-8), below_zero_from: Some(nov(15)) };
    let badge = forecast_badge(&outlook, true, TODAY, settings()).unwrap();
    assert_eq!((badge.level, badge.text.as_str()), (AlertLevel::Over, "Short by 8,00 € until your salary"));
    let calendar = forecast_badge(&outlook, false, TODAY, settings()).unwrap();
    assert_eq!(calendar.text, "Short by 8,00 € before the period ends");

    for period in &mut outlook.periods {
        period.lowest.below_zero_from = None;
    }
    assert_eq!(forecast_badge(&outlook, true, TODAY, settings()), None);
}

#[test]
fn a_bill_in_the_middle_of_the_next_period_is_in_its_row_and_badge() {
    // 50 € now, 2,000 € of salary on the 16th, 1,200 € of rent on the 17th,
    // and an insurance of 900 € on the 30th.
    let mut outlook = outlook();
    let next = &mut outlook.periods[1];
    next.end = nov(30);
    next.lowest = LowPoint { date: nov(30), balance: eur(-50), below_zero_from: Some(nov(30)) };
    let rows = period_rows(&outlook, true, TODAY, settings());
    let row = (rows[2].title.as_str(), rows[2].subtitle.as_str(), rows[2].balance);
    assert_eq!(row, ("Next Period", "Lowest on 30 Nov", eur(-50)));
    let badge = forecast_badge(&outlook, true, TODAY, settings()).unwrap();
    assert_eq!((badge.level, badge.text.as_str()), (AlertLevel::Approaching, "Short by 50,00 € from 30 Nov"));
}

#[test]
fn the_details_say_what_is_left_per_day() {
    let mut outlook = outlook();
    let details = |outlook: &Outlook, salary_periods| -> Vec<String> {
        let lines = details(outlook, salary_periods, TODAY, settings()).into_iter();
        lines.inspect(|line| assert!(!line.negative)).map(|line| line.text).collect()
    };
    assert_eq!(details(&outlook, true), ["About 23,00 € per day until your salary"]);
    outlook.per_day = Some(eur(0));
    assert_eq!(details(&outlook, false), ["Nothing is left to spend per day after the payments still due."]);
    outlook.per_day = None;
    assert!(details(&outlook, true).is_empty());
}

#[test]
fn a_late_salary_is_named_with_the_balance_without_it() {
    let mut outlook = outlook();
    let without = LowPoint { date: nov(17), balance: eur(-3_070), below_zero_from: Some(nov(17)) };
    outlook.late_salary = Some(LateSalary { expected: nov(13), assumed: nov(16), without: Some(without) });
    let line = |text: &str, negative| Line { text: text.to_string(), negative };
    let late = line("Your salary is late and assumed for 16 Nov.", false);
    let lines = details(&outlook, true, TODAY, settings());
    assert_eq!(lines[..2], [late.clone(), line("Without your salary, the lowest balance is -3.070,00 €.", true)]);
    let enough = LowPoint { balance: eur(20), below_zero_from: None, ..without };
    outlook.late_salary = Some(LateSalary { expected: nov(13), assumed: nov(16), without: Some(enough) });
    assert!(!details(&outlook, true, TODAY, settings())[1].negative);
    outlook.late_salary = Some(LateSalary { expected: nov(13), assumed: nov(16), without: None });
    let lines = details(&outlook, true, TODAY, settings());
    assert_eq!(lines, [late, line("About 23,00 € per day until your salary", false)]);
}

#[test]
fn per_day_amounts_drop_cents_from_ten_on() {
    let minor = |minor| Money::from_minor(minor, Currency::EUR);
    assert_eq!(per_day_amount(minor(2_399)), minor(2_300), "rounded down");
    assert_eq!(per_day_amount(minor(1_000)), minor(1_000));
    assert_eq!(per_day_amount(minor(999)), minor(999), "small amounts keep their cents");
    assert_eq!(per_day_amount(minor(0)), minor(0));
}

#[test]
fn the_note_says_what_the_forecast_is_based_on_and_how_old_the_lists_are() {
    let mut outlook = outlook();
    let spending = "From your regular payments and everyday spending in the last 6 periods.";
    assert_eq!(note(&outlook), spending, "nothing about lists that were never read");
    outlook.everyday_from = None;
    assert_eq!(note(&outlook), "From your payments only: everyday spending can be estimated after 3 complete periods.");
    outlook.everyday_from = Some(6);
    let of_kind = |kind, at, complete, outdated| BankList { account: 1, kind, at: Timestamp(at), complete, outdated };
    let list = |at, complete, outdated| of_kind(HeldKind::StandingOrders, at, complete, outdated);
    let (old, new) = (1_794_636_000, 1_794_700_000);
    for (kind, lists) in
        [(HeldKind::StandingOrders, "Standing orders"), (HeldKind::ScheduledTransfers, "Scheduled transfers")]
    {
        outlook.lists = vec![of_kind(kind, new, true, false)];
        let as_of = format!("{spending} {lists} as of {}.", format_timestamp(Timestamp(new)));
        assert_eq!(note(&outlook), as_of, "only the kind that was read");
    }
    outlook.lists = vec![list(new, true, false), of_kind(HeldKind::ScheduledTransfers, old, true, false)];
    let as_of =
        format!("{spending} Standing orders and scheduled transfers as of {}.", format_timestamp(Timestamp(old)));
    assert_eq!(note(&outlook), as_of, "the older one");
    for (complete, outdated) in [(false, false), (true, true)] {
        outlook.lists[0] = list(new, complete, outdated);
        assert_eq!(note(&outlook), format!("{as_of} Some may be missing or have changed since."));
    }
    outlook.lists.clear();
    outlook.list_missing = true;
    assert_eq!(note(&outlook), format!("{spending} A list of orders couldn’t be fetched from your bank yet."));
}

#[test]
fn payments_are_listed_by_period_with_what_they_leave() {
    let mut outlook = outlook();
    outlook.ahead = vec![
        AheadPayment { transaction: 9, date: nov(20), amount: eur(-950), name: String::new(), booked: false },
        AheadPayment { transaction: 8, date: nov(17), amount: eur(-50), name: "Strom".into(), booked: true },
    ];
    let [current, next] = due_groups(&outlook, true, TODAY, settings());
    assert_eq!(
        (current.title.as_str(), current.summary.as_str()),
        ("Still Due Until Your Salary", "40,00 € in 1 payment")
    );
    assert_eq!(current.rows.len(), 1);
    assert_eq!(current.rows[0].subtitle, "expected 10 Nov, late · Monthly");
    assert_eq!(current.rows[0].balance_after, Some(eur(860)));
    assert!(matches!(&current.rows[0].leads_to, LeadsTo::Recurring { cadence, .. } if cadence == "Monthly"));

    assert_eq!(next.title, "Due in the Next Period");
    assert_eq!(next.summary, "3.390,00 € in 1 payment · 2.800,00 € coming in · 2 not counted");
    let subtitles: Vec<&str> = next.rows.iter().map(|row| row.subtitle.as_str()).collect();
    assert_eq!(
        subtitles,
        [
            "16 Nov · Your salary, if it comes as usual",
            "17 Nov · Standing order",
            "20 Nov · after this period, not counted yet",
            "17 Nov · already in the balance",
        ]
    );
    assert_eq!(next.rows[2].name, "Unknown");
    assert_eq!((next.rows[3].balance_after, &next.rows[3].leads_to), (None, &LeadsTo::Entry { transaction: 8 }));
    assert_eq!(balance_after_text(eur(-270), settings()), "then -270,00 €");

    outlook.payments.clear();
    outlook.ahead.clear();
    outlook.periods[1].coming_in = eur(0);
    let [current, next] = due_groups(&outlook, false, TODAY, settings());
    assert_eq!(current.title, "Still Due in This Period");
    assert_eq!(current.summary, "Nothing more is due in this period.");
    assert_eq!(next.summary, "Nothing is due in the next period yet.");
    assert!(current.rows.is_empty() && next.rows.is_empty());
}

#[test]
fn a_payment_says_where_it_is_known_from_and_how_sure_it_is() {
    let subtitle = |day, source, certainty| {
        let payment = ExpectedPayment { certainty, ..expected(day, -5, 0, "Verein", source) };
        due_row(&payment, TODAY, settings()).subtitle
    };
    let sure = Certainty::Expected;
    assert_eq!(subtitle(17, ExpectedSource::Entry { transaction: 3 }, sure), "17 Nov · Pending");
    assert_eq!(subtitle(13, ExpectedSource::ScheduledTransfer, sure), "expected 13 Nov, late · Scheduled transfer");
    assert_eq!(subtitle(13, ExpectedSource::Order(7), sure), "13 Nov · Sent, not booked yet", "not late");
    assert_eq!(
        subtitle(17, ExpectedSource::ScheduledTransfer, Certainty::OutcomeUnknown),
        "17 Nov · Scheduled transfer · outcome unknown"
    );
    let order = ExpectedSource::StandingOrder { period: StandingOrderPeriod::Weekly, cycle: 2 };
    assert_eq!(subtitle(17, order, Certainty::SuspensionUnclear), "17 Nov · Standing order · may be suspended");
}

#[test]
fn a_card_bill_says_what_is_on_it_and_what_is_still_to_come() {
    let bill = |until_then| {
        let source =
            ExpectedSource::CardBill { card: 3, statement: nov(16), so_far: eur(520), until_then: eur(until_then) };
        due_row(&expected(17, -520 - until_then, 0, "Visa", source), TODAY, settings())
    };
    assert_eq!(bill(260).subtitle, "17 Nov · Card bill: 520,00 € so far, about 260,00 € until 16 Nov");
    assert_eq!(bill(0).subtitle, "17 Nov · Card bill of 16 Nov");
    assert_eq!((bill(0).name.as_str(), bill(0).leads_to), ("Visa", LeadsTo::Nothing));

    let mut outlook = outlook();
    let before = details(&outlook, true, TODAY, settings()).len();
    outlook.later_bills = vec![LaterBill { card: "Visa {date}".to_string(), bought_after: nov(16), debit: nov(17) }];
    let lines = details(&outlook, true, TODAY, settings());
    let text = "What you buy with Visa {date} after 16 Nov is debited on 17 Nov, after this forecast.";
    assert_eq!((lines.len(), lines[before].text.as_str()), (before + 1, text));
}

#[test]
fn an_account_shows_its_lowest_balance_of_each_period() {
    let row = account_row(&AccountOutlook { account: 5, periods: outlook().periods }, TODAY);
    let subtitle = "Lowest on 15 Nov, in the next period on 17 Nov".to_string();
    assert_eq!(row, AccountRow { account: 5, subtitle, lowest: [eur(350), eur(-270)] });
}

#[test]
fn the_chart_is_told_with_both_lowest_balances() {
    let outlook = outlook();
    assert_eq!(
        chart_summary(&outlook, true, TODAY, settings()).as_deref(),
        Some(
            "Balance today 900,00 €. Lowest until your salary: 350,00 € on 15 Nov. Lowest in the next period: \
             -270,00 € on 17 Nov. Expected -270,00 € on 17 Nov. 3 payments still due."
        )
    );
    assert_eq!(chart_summary(&Outlook { actual: Vec::new(), ..outlook }, true, TODAY, settings()), None);
}
