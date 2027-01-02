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

// Recurring payments on synthetic histories with an injected today.

use super::*;
use crate::reports::{ManualRecurring, PeriodMode, ProposalError, RecurringProposal, ReportDataError};
use crate::BookingStatus;
use crate::{AccountType, Database};

const GIRO: u64 = 1;
const SAVINGS: u64 = 2;
pub(super) const GIRO_IBAN: &str = "DE89370400440532013000";
pub(super) const SAVINGS_IBAN: &str = "DE02120300000000202051";
pub(super) const TELEKOM_IBAN: &str = "DE75512108001245126199";
const TODAY: (i32, u32, u32) = (2026, 11, 17);

pub(super) fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

pub(super) fn today() -> Date {
    date(TODAY.0, TODAY.1, TODAY.2)
}

pub(super) fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

pub(super) fn database() -> Database {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(0));
    database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(0));
    database.account_mut(GIRO).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database
}

pub(super) fn tx(counterparty: &str, minor: i64, day: Date) -> Transaction {
    Transaction {
        account_id: GIRO,
        counterparty: counterparty.to_string(),
        amount: eur(minor),
        booking_date: day,
        status: BookingStatus::Booked,
        ..Transaction::default()
    }
}

pub(super) fn debit(counterparty: &str, creditor: &str, mandate: &str, minor: i64, day: Date) -> Transaction {
    Transaction {
        creditor_id: Some(creditor.to_string()),
        mandate_reference: Some(mandate.to_string()),
        ..tx(counterparty, minor, day)
    }
}

pub(super) fn push(database: &mut Database, mut tx: Transaction) {
    tx.id = database.transactions.len() as u64 + 1;
    database.transactions.push(tx);
}

/// Day `day` of the month `offset` months after `start` (clamped).
pub(super) fn monthly(start: (i32, u32), offset: i64, day: u32) -> Date {
    let (year, month) = add_months(i64::from(start.0), start.1, offset);
    month_day(year, month, day)
}

pub(super) fn series(database: &Database, today: Date) -> Vec<RecurringSeries> {
    Analysis::build(database, today).recurring(ReportScope::All).unwrap().series
}

pub(super) fn only(database: &Database, today: Date) -> RecurringSeries {
    let mut found = series(database, today);
    assert_eq!(found.len(), 1, "{found:#?}");
    found.remove(0)
}

#[test]
fn a_monthly_payment_on_the_31st_is_clamped_to_short_months() {
    let mut database = database();
    // 31 Jan, 28 Feb, 31 Mar, 30 Apr … 31 Oct 2026.
    for offset in 0..10 {
        push(
            &mut database,
            debit("Fitness First", "DE98ZZZ09999999999", "FF-1", -2_999, monthly((2026, 1), offset, 31)),
        );
    }

    let found = only(&database, today());

    assert_eq!(found.cadence, Cadence::Monthly);
    assert_eq!(found.amount_kind, AmountKind::Fixed);
    assert_eq!(found.expected_amount, eur(2_999));
    assert_eq!(found.last_date, date(2026, 10, 31));
    assert_eq!(found.next_date, date(2026, 11, 30), "the 31st clamped to November's 30th");
    assert_eq!(found.status, SeriesStatus::Active);
    assert_eq!(found.direction(), Direction::Out);
    assert_eq!(found.transactions.len(), 10);
    assert!(found.confidence >= MIN_FORECAST_CONFIDENCE, "{}", found.confidence);
    assert!(matches!(found.key.payee, PayeeKey::Mandate { .. }));
    // February: next after 31 Jan is 28 Feb.
    let detected = &Analysis::build(&database, today()).recurring[0];
    assert_eq!(detected.next_after(date(2026, 1, 31)), date(2026, 2, 28));
    assert_eq!(detected.next_after(date(2028, 1, 31)), date(2028, 2, 29), "leap year");
}

#[test]
fn weekly_quarterly_and_yearly_cadences_are_recognised() {
    let mut database = database();
    for week in 0..8 {
        push(&mut database, tx("Putzhilfe Meier", -6_000, date(2026, 9, 25).add_days(7 * week)));
    }
    for quarter in 0..6 {
        push(&mut database, tx("HUK-COBURG", -18_750, monthly((2025, 7), 3 * quarter, 1)));
    }
    // Two yearly payments: a series, but not one to rely on.
    push(&mut database, tx("ADAC", -9_400, date(2025, 3, 2)));
    push(&mut database, tx("ADAC", -9_400, date(2026, 3, 2)));

    let found = series(&database, today());
    let by_name = |name: &str| found.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name}: {found:#?}"));

    let weekly = by_name("Putzhilfe Meier");
    assert_eq!((weekly.cadence, weekly.next_date), (Cadence::Weekly, date(2026, 11, 20)));
    let quarterly = by_name("HUK-COBURG");
    assert_eq!((quarterly.cadence, quarterly.next_date), (Cadence::Quarterly, date(2027, 1, 1)));
    let yearly = by_name("ADAC");
    assert_eq!((yearly.cadence, yearly.next_date), (Cadence::Yearly, date(2027, 3, 2)));
    assert!(yearly.confidence < MIN_FORECAST_CONFIDENCE, "two payments: {}", yearly.confidence);
    assert!(!yearly.is_reliable());
    assert_eq!(found.len(), 3);
}

#[test]
fn a_missed_month_is_tolerated_but_lowers_confidence() {
    let mut database = database();
    for offset in (0..12).filter(|&offset| offset != 5) {
        push(&mut database, tx("Stadtwerke", -7_800, monthly((2025, 11), offset, 15)));
    }
    let mut regular = database.clone();
    push(&mut regular, tx("Stadtwerke", -7_800, monthly((2025, 11), 5, 15)));

    let gapped = only(&database, today());
    let complete = only(&regular, today());

    assert_eq!(gapped.cadence, Cadence::Monthly);
    assert_eq!(gapped.next_date, date(2026, 11, 15));
    assert!(gapped.confidence < complete.confidence, "{} vs {}", gapped.confidence, complete.confidence);
}

#[test]
fn a_price_change_is_named_and_the_new_amount_expected() {
    let mut database = database();
    for offset in 0..12 {
        let minor = if offset < 9 { -999 } else { -1_199 };
        push(&mut database, tx("Spotify AB", minor, monthly((2025, 12), offset, 4)));
    }

    let found = only(&database, today());

    assert_eq!(found.amount_kind, AmountKind::Fixed);
    assert_eq!(found.expected_amount, eur(1_199));
    assert_eq!(found.price_change, Some(PriceChange { from: eur(999), to: eur(1_199), since: date(2026, 9, 4) }));
    // A year later the change is no news.
    assert_eq!(only(&database, date(2027, 9, 1)).price_change, None);
}

#[test]
fn a_variable_bill_expects_the_median_of_the_latest_three() {
    let mut database = database();
    for (offset, minor) in [-4_210, -3_890, -5_120, -4_400, -3_700, -4_950, -4_020, -4_600].into_iter().enumerate() {
        let day = monthly((2026, 3), offset as i64, 10);
        push(
            &mut database,
            Transaction { counterparty_iban: Some(TELEKOM_IBAN.to_string()), ..tx("Telekom", minor, day) },
        );
    }

    let found = only(&database, today());

    assert_eq!(found.amount_kind, AmountKind::Variable);
    assert_eq!(found.expected_amount, eur(4_600), "median of 49.50, 40.20, 46.00");
    assert_eq!(found.price_change, None);

    // The same amounts by name only: shopping, not a bill.
    let mut shopping = database.clone();
    for tx in shopping.transactions.filter_mut(|tx| tx.counterparty_iban.is_some()) {
        tx.counterparty_iban = None;
    }
    assert!(series(&shopping, today()).is_empty());
}

#[test]
fn amounts_varying_too_much_are_no_series() {
    let mut database = database();
    for (offset, minor) in [-1_000, -9_000, -2_500, -15_000, -500, -7_000].into_iter().enumerate() {
        push(&mut database, tx("Baumarkt", minor, monthly((2026, 5), offset as i64, 12)));
    }
    // Weekly but varying: everyday shopping, not a fixed cost.
    for week in 0..20 {
        push(&mut database, tx("REWE", -4_000 - (week % 4) * 900, date(2026, 6, 6).add_days(7 * week)));
    }

    assert!(series(&database, today()).is_empty());
}

#[test]
fn a_subscription_stands_out_among_one_off_purchases_from_the_same_shop() {
    let mut database = database();
    for offset in 0..10 {
        push(&mut database, tx("AMAZON EU S.A R.L.", -899, monthly((2026, 1), offset, 9)));
    }
    for (day, minor) in [
        (date(2026, 1, 20), -2_350),
        (date(2026, 3, 2), -4_510),
        (date(2026, 3, 30), -11_200),
        (date(2026, 6, 14), -1_599),
        (date(2026, 8, 21), -6_740),
        (date(2026, 9, 9), -3_300),
    ] {
        push(&mut database, tx("AMAZON EU S.A R.L.", minor, day));
    }

    let found = only(&database, today());

    assert_eq!(found.expected_amount, eur(899));
    assert_eq!(found.cadence, Cadence::Monthly);
    assert_eq!(found.transactions.len(), 10);
}

#[test]
fn paypal_payments_split_by_mandate() {
    let mut database = database();
    const PAYPAL: &str = "LU96ZZZ0000000000000000058";
    for offset in 0..6 {
        push(&mut database, debit("PayPal Europe", PAYPAL, "MANDATE-NETFLIX", -1_399, monthly((2026, 5), offset, 8)));
        push(&mut database, debit("PayPal Europe", PAYPAL, "MANDATE-DISNEY", -999, monthly((2026, 5), offset, 20)));
    }

    let found = series(&database, today());

    assert_eq!(found.len(), 2);
    let amounts: Vec<Money> = found.iter().map(|s| s.expected_amount).collect();
    assert!(amounts.contains(&eur(1_399)) && amounts.contains(&eur(999)), "{amounts:?}");
    assert_ne!(found[0].key.payee, found[1].key.payee);
}

#[test]
fn a_late_payment_is_possibly_ended_only_after_the_grace_window_and_ended_later() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, tx("Netflix", -1_399, monthly((2026, 1), offset, 8)));
    }
    // Next expected on 8 July; grace half a month (15 days).
    let status_on = |today: Date| only(&database, today).status;

    assert_eq!(status_on(date(2026, 7, 8)), SeriesStatus::Active);
    assert_eq!(status_on(date(2026, 7, 23)), SeriesStatus::Active, "last day of the grace window");
    assert_eq!(status_on(date(2026, 7, 24)), SeriesStatus::PossiblyEnded);
    assert_eq!(status_on(date(2026, 9, 21)), SeriesStatus::PossiblyEnded, "75 days late");
    assert_eq!(status_on(date(2026, 9, 22)), SeriesStatus::Ended, "more than 2.5 months late");
    assert_eq!(Cadence::Weekly.grace_days(), 5, "at least five days");
}

#[test]
fn the_users_decisions_apply_and_can_be_taken_back() {
    let mut database = database();
    for offset in 0..8 {
        push(&mut database, tx("Fitness Club", -2_999, monthly((2026, 1), offset, 1)));
        push(&mut database, tx("Bäckerei Schmidt", -1_250, monthly((2026, 3), offset, 5)));
    }
    let found = series(&database, today());
    let gym = found.iter().find(|s| s.name == "Fitness Club").unwrap().clone();
    let bakery = found.iter().find(|s| s.name == "Bäckerei Schmidt").unwrap().clone();

    database.set_recurring_override(bakery.key.clone(), Some(RecurringDecision::NotRecurring)).unwrap();
    database.set_recurring_override(gym.key.clone(), Some(RecurringDecision::Ended { last: gym.last_date })).unwrap();
    let analysis = Analysis::build(&database, today());
    let found = analysis.recurring(ReportScope::All).unwrap().series;

    assert_eq!(found.len(), 1, "the bakery isn't recurring");
    assert_eq!(found[0].status, SeriesStatus::Ended);
    assert_eq!(found[0].decision.as_ref().map(|d| &d.key), Some(&gym.key));
    assert_eq!(analysis.recurring(ReportScope::All).unwrap().monthly_out, eur(0), "ended");
    assert!(analysis.series_transactions(&bakery.key).is_empty());

    // A new payment: it resumed, the decision no longer applies.
    push(&mut database, tx("Fitness Club", -2_999, date(2026, 11, 2)));
    assert_eq!(only(&database, today()).status, SeriesStatus::Active);

    // Taking a decision back.
    database.set_recurring_override(bakery.key.clone(), None).unwrap();
    assert_eq!(series(&database, today()).len(), 2);
    assert_eq!(database.recurring_overrides().len(), 1);
}

#[test]
fn a_decision_follows_a_price_change_but_not_to_another_subscription() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, tx("Streaming", -799, monthly((2026, 4), offset, 3)));
        push(&mut database, tx("Streaming", -1_799, monthly((2026, 4), offset, 20)));
    }
    let key = |minor| SeriesKey {
        payee: PayeeKey::Name("streaming".to_string()),
        direction: Direction::Out,
        amount: eur(minor),
    };
    database.set_recurring_override(key(699), Some(RecurringDecision::NotRecurring)).unwrap();

    let found = only(&database, today());

    assert_eq!(found.expected_amount, eur(1_799), "7.99 is within two euros of 6.99, 17.99 isn't");
}

#[test]
fn invalid_decisions_are_refused() {
    let mut database = database();
    let key = |payee| SeriesKey { payee, direction: Direction::Out, amount: eur(100) };
    for payee in [
        PayeeKey::Name("ACME GmbH".to_string()),
        PayeeKey::Name(String::new()),
        PayeeKey::Iban("DE00 1234".to_string()),
        PayeeKey::Mandate { creditor_id: "DE98ZZZ09999999999".to_string(), mandate: "mndt 1".to_string() },
    ] {
        assert_eq!(
            database.set_recurring_override(key(payee.clone()), Some(RecurringDecision::NotRecurring)),
            Err(ReportDataError::InvalidSeries),
            "{payee:?}"
        );
    }
    let zero = SeriesKey { amount: eur(0), ..key(PayeeKey::Name("acme".to_string())) };
    assert_eq!(
        database.set_recurring_override(zero, Some(RecurringDecision::NotRecurring)),
        Err(ReportDataError::InvalidSeries)
    );
    assert!(database.recurring_overrides().is_empty());
}

#[test]
fn own_transfers_and_card_statements_are_not_listed() {
    let mut database = database();
    for offset in 0..8 {
        let day = monthly((2026, 3), offset, 2);
        push(
            &mut database,
            Transaction { counterparty_iban: Some(SAVINGS_IBAN.to_string()), ..tx("Me", -20_000, day) },
        );
        push(&mut database, tx("Kreditkartenabrechnung", -45_000 - offset * 1_000, monthly((2026, 3), offset, 22)));
    }
    database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));

    let analysis = Analysis::build(&database, today());

    assert!(analysis.recurring(ReportScope::All).unwrap().series.is_empty());
    assert_eq!(analysis.recurring.len(), 1, "the transfer to savings is a series for the forecast");
    assert!(analysis.recurring[0].series.own_transfer);
}

#[test]
fn regular_income_and_the_salary_are_series_too() {
    let mut database = database();
    database.set_period_mode(PeriodMode::Salary).unwrap();
    for offset in 0..14 {
        let payday = crate::reports::PayDay::DayOfMonth { day: 31, shift: crate::reports::Shift::Earlier };
        let (year, month) = add_months(2025, 10, offset);
        push(
            &mut database,
            Transaction {
                transaction_code: Some("153".to_string()),
                ..tx("ACME GmbH", 320_000, payday.date_in(year as i32, month))
            },
        );
        push(&mut database, tx("Familienkasse", 25_500, monthly((2025, 10), offset, 5)));
    }

    let report = Analysis::build(&database, today()).recurring(ReportScope::All).unwrap();

    assert_eq!(report.series.len(), 2);
    assert!(report.series.iter().all(|s| s.direction() == Direction::In));
    let salary = report.series.iter().find(|s| s.name == "ACME GmbH").unwrap();
    assert!(salary.salary);
    assert!(!report.series.iter().find(|s| s.name == "Familienkasse").unwrap().salary);
    assert_eq!(report.monthly_in, eur(345_500));
    assert_eq!(report.monthly_out, eur(0));
}

#[test]
fn the_report_follows_the_scope_and_sums_per_month() {
    let mut database = database();
    for week in 0..10 {
        push(&mut database, tx("Putzhilfe", -5_000, date(2026, 9, 11).add_days(7 * week)));
    }
    for quarter in 0..4 {
        push(&mut database, tx("Versicherung", -30_000, monthly((2025, 12), 3 * quarter, 1)));
    }
    push(&mut database, Transaction { account_id: SAVINGS, ..tx("Depotgebühr", -1_000, date(2026, 1, 3)) });
    for offset in 1..10 {
        push(
            &mut database,
            Transaction { account_id: SAVINGS, ..tx("Depotgebühr", -1_000, monthly((2026, 1), offset, 3)) },
        );
    }

    let analysis = Analysis::build(&database, today());
    let all = analysis.recurring(ReportScope::All).unwrap();
    let giro = analysis.recurring(ReportScope::Account(GIRO)).unwrap();

    assert_eq!(all.series.len(), 3);
    assert_eq!(giro.series.len(), 2);
    // 50 € weekly = 216.67 € a month, 300 € quarterly = 100 €.
    assert_eq!(giro.monthly_out, eur(21_667 + 10_000));
    assert_eq!(all.monthly_out, eur(21_667 + 10_000 + 1_000));
    let key = &giro.series[0].key;
    assert_eq!(analysis.series_transactions(key), giro.series[0].transactions);
}

#[test]
fn entries_dated_ahead_count_with_their_own_date() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, tx("Hausverwaltung", -95_000, monthly((2026, 7), offset, 1)));
    }
    // The standing order for 1 December already shows (17 November).
    let found = only(&database, today());

    assert_eq!(found.last_date, date(2026, 12, 1));
    assert_eq!(found.next_date, date(2027, 1, 1));
    assert_eq!(found.status, SeriesStatus::Active);
}

#[test]
fn payments_around_the_turn_of_the_month_keep_their_typical_day() {
    assert_eq!(typical_day(&[30, 31, 1, 29, 1, 30]), Some(31), "not the 16th");
    assert_eq!(typical_day(&[1, 2, 1, 3, 31]), Some(1));
    assert_eq!(typical_day(&[14, 15, 16]), Some(15));
    assert_eq!(typical_day(&[]), None);

    let mut database = database();
    // Due on the 1st, booked the banking day before when that is a weekend.
    for day in
        [date(2026, 4, 30), date(2026, 6, 1), date(2026, 6, 30), date(2026, 7, 31), date(2026, 9, 1), date(2026, 9, 30)]
    {
        push(&mut database, tx("Hausverwaltung", -95_000, day));
    }
    let found = only(&database, date(2026, 10, 20));
    assert_eq!(found.next_date, date(2026, 10, 31), "the month's end, near a month after 30 September");
}

// Adversarial histories.

#[test]
fn a_subscription_survives_one_off_purchases_close_to_its_amount() {
    let mut database = database();
    const AMAZON: &str = "LU96ZZZ0000000000000000058";
    for offset in 0..10 {
        push(&mut database, debit("AMAZON PAYMENTS", AMAZON, "AMZ-1", -899, monthly((2026, 1), offset, 9)));
    }
    // Small purchases through the same mandate, within two euros of it.
    for (day, minor) in [(date(2026, 2, 17), -749), (date(2026, 5, 2), -1_049), (date(2026, 7, 23), -999)] {
        push(&mut database, debit("AMAZON PAYMENTS", AMAZON, "AMZ-1", minor, day));
    }

    let found = only(&database, today());

    assert_eq!((found.cadence, found.amount_kind), (Cadence::Monthly, AmountKind::Fixed));
    assert_eq!(found.expected_amount, eur(899));
    assert_eq!(found.transactions.len(), 10);
    assert_eq!(found.next_date, date(2026, 11, 9));
}

#[test]
fn a_first_payment_at_a_new_price_on_time_is_a_price_change() {
    let mut database = database();
    // 12.99 € until October, then the first payment at 13.99 €.
    for offset in 0..10 {
        push(&mut database, tx("Netflix", -1_299, monthly((2026, 1), offset, 8)));
    }
    push(&mut database, tx("Netflix", -1_399, date(2026, 11, 8)));

    // Not "12.99 € due on 8 November" again: that payment came.
    let found = only(&database, today());
    assert_eq!((found.expected_amount, found.next_date), (eur(1_399), date(2026, 12, 8)));
    assert_eq!(found.price_change, Some(PriceChange { from: eur(1_299), to: eur(1_399), since: date(2026, 11, 8) }));
    assert_eq!(found.transactions.len(), 11);

    // A purchase of another amount on the usual day is no price change.
    let mut purchase = database.clone();
    purchase.transactions.make_mut(purchase.transactions.len() - 1).amount = eur(-4_999);
    let found = only(&purchase, today());
    assert_eq!((found.expected_amount, found.price_change), (eur(1_299), None));

    // A payment of another amount off the usual day is a one-off, no
    // price change.
    let mut one_off = database.clone();
    one_off.transactions.make_mut(one_off.transactions.len() - 1).booking_date = date(2026, 10, 20);
    let found = only(&one_off, today());
    assert_eq!((found.expected_amount, found.next_date), (eur(1_299), date(2026, 11, 8)));
}

#[test]
fn weekly_shopping_at_one_supermarket_is_no_fixed_cost() {
    let mut database = database();
    // Mostly the same basket, now and then a little more or less.
    for week in 0..30 {
        let minor = match week % 5 {
            0 => -5_230,
            1 => -4_870,
            2 => -5_010,
            3 => -5_480,
            _ => -4_950,
        };
        push(&mut database, tx("REWE Markt", minor, date(2026, 4, 25).add_days(7 * week)));
    }

    assert!(series(&database, today()).is_empty(), "{:#?}", series(&database, today()));
}

#[test]
fn a_quarterly_mandate_is_recognised_with_a_late_booking() {
    let mut database = database();
    for day in [date(2025, 1, 15), date(2025, 4, 15), date(2025, 7, 17), date(2025, 10, 15), date(2026, 1, 19)] {
        push(&mut database, debit("Rundfunk ARD ZDF", "DE15ZZZ00000014286", "BTX-1", -5_508, day));
    }
    for day in [date(2026, 4, 15), date(2026, 7, 15), date(2026, 10, 15)] {
        push(&mut database, debit("Rundfunk ARD ZDF", "DE15ZZZ00000014286", "BTX-1", -5_508, day));
    }

    let found = only(&database, today());

    assert_eq!(found.cadence, Cadence::Quarterly);
    assert_eq!(found.next_date, date(2027, 1, 15));
    assert!(found.is_reliable(), "{}", found.confidence);
}

#[test]
fn a_decision_stays_with_its_series_when_a_second_one_appears_nearby() {
    let mut database = database();
    for offset in 0..8 {
        push(&mut database, tx("Apple", -99, monthly((2026, 3), offset, 3)));
    }
    let icloud = only(&database, today());
    database.set_recurring_override(icloud.key.clone(), Some(RecurringDecision::NotRecurring)).unwrap();
    // A second subscription with the same payee, two euros more.
    for offset in 0..6 {
        push(&mut database, tx("Apple", -299, monthly((2026, 5), offset, 21)));
    }

    let found = only(&database, today());

    assert_eq!(found.expected_amount, eur(299), "the 0.99 € one stays hidden, the new one shows");
}

pub(super) fn by_iban(counterparty: &str, iban: &str, minor: i64, day: Date) -> Transaction {
    Transaction { counterparty_iban: Some(iban.to_string()), ..tx(counterparty, minor, day) }
}

/// Marks the payments `ids` as recurring with `cadence` and the proposal's
/// amount and next date.
fn mark(database: &mut Database, ids: &[u64], cadence: Cadence) -> RecurringProposal {
    mark_on(database, ids, cadence, today())
}

/// [`mark`] on `day`.
pub(super) fn mark_on(database: &mut Database, ids: &[u64], cadence: Cadence, day: Date) -> RecurringProposal {
    let analysis = Analysis::build(database, day);
    let chosen: Vec<&Transaction> = database.transactions.iter().filter(|tx| ids.contains(&tx.id)).collect();
    let proposal = analysis.recurring_proposal(&chosen).unwrap();
    let next = proposal.proposed_next(cadence, day);
    let manual = proposal.manual(cadence, proposal.key.amount, next);
    database.set_manual_recurring(None, manual).unwrap();
    proposal
}

#[test]
fn a_mandates_new_amount_is_expected_at_once() {
    let paid = |mandate: bool, amounts: &[i64]| {
        let mut database = database();
        for (offset, &minor) in amounts.iter().enumerate() {
            let day = monthly((2026, 1), offset as i64, 10);
            let payment = match mandate {
                true => debit("Strom", "DE98ZZZ09999999999", "S-1", minor, day),
                false => by_iban("Strom", TELEKOM_IBAN, minor, day),
            };
            push(&mut database, payment);
        }
        let today = monthly((2026, 1), amounts.len() as i64 - 1, 11);
        only(&database, today)
    };
    let usual = [-8_000, -8_000, -8_000, -8_000];
    let then = |more: &[i64]| [&usual[..], more].concat();
    let dearer = paid(true, &then(&[-12_000]));
    assert_eq!((dearer.amount_kind, dearer.expected_amount), (AmountKind::Fixed, eur(12_000)));
    let change = PriceChange { from: eur(8_000), to: eur(12_000), since: date(2026, 5, 10) };
    assert_eq!(dearer.price_change, Some(change));
    // Two payments before are enough, one isn't.
    assert_eq!(paid(true, &[-8_000, -8_000, -12_000]).expected_amount, eur(12_000));
    // Up to double; a lower one only once it came twice.
    for (minor, expected) in [(-4_000, 8_000), (-6_000, 8_000), (-16_000, 16_000), (-16_001, 8_000)] {
        assert_eq!(paid(true, &then(&[minor])).expected_amount, eur(expected), "{minor}");
    }
    assert_eq!(paid(true, &then(&[-5_000, -5_000])).expected_amount, eur(5_000));
    // A single one after all, and amounts that varied before.
    assert_eq!(paid(true, &then(&[-12_000, -8_000])).expected_amount, eur(8_000));
    assert_eq!(paid(true, &[-8_000, -10_000, -9_000, -12_000]).expected_amount, eur(10_000));
    // An account or a name may stand for more than one contract.
    assert_eq!(paid(false, &then(&[-12_000])).expected_amount, eur(8_000));
}

#[test]
fn a_mandates_new_amount_must_come_on_time_and_be_its_only_payment() {
    let electricity = |minor, day| debit("Strom", "DE98ZZZ09999999999", "S-1", minor, day);
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, electricity(-8_000, monthly((2026, 1), offset, 10)));
    }
    let mut late = database.clone();
    push(&mut late, electricity(-12_000, date(2026, 7, 17)));
    assert_eq!(only(&late, date(2026, 7, 18)).expected_amount, eur(8_000), "37 days later");
    push(&mut database, electricity(-1_000, date(2026, 7, 1)));
    let mut near = database.clone();
    for day in [date(2026, 2, 20), date(2026, 3, 25), date(2026, 4, 20)] {
        push(&mut near, electricity(-1_000, day));
    }
    push(&mut near, electricity(-8_800, date(2026, 7, 10)));
    let found = series(&near, date(2026, 7, 11));
    let bill = found.iter().find(|series| series.transactions.len() == 7).unwrap();
    assert_eq!(bill.expected_amount, eur(8_000), "the median of a varying one");
    push(&mut database, electricity(-12_000, date(2026, 7, 10)));
    let found = series(&database, date(2026, 7, 11));
    assert!(found.iter().all(|series| series.expected_amount != eur(12_000)), "{found:#?}");
}

#[test]
fn a_yearly_mandates_new_amount_is_expected_at_once() {
    let mut database = database();
    for (year, minor) in [(2023, -48_000), (2024, -48_000), (2025, -48_000), (2026, -64_000)] {
        push(&mut database, debit("Allianz", "DE98ZZZ09999999999", "KFZ-1", minor, date(year, 12, 4)));
    }
    let found = only(&database, date(2026, 12, 10));
    assert_eq!((found.expected_amount, found.next_date), (eur(64_000), date(2027, 12, 4)));
    assert!(found.is_reliable());
}

#[test]
fn a_quarterly_payment_with_a_price_change_expects_the_new_amount() {
    let mut database = database();
    for quarter in 0..8 {
        let minor = if quarter < 6 { -18_750 } else { -19_990 };
        push(&mut database, by_iban("Wasserverband", TELEKOM_IBAN, minor, monthly((2025, 1), 3 * quarter, 15)));
    }

    let found = only(&database, today());

    assert_eq!(found.cadence, Cadence::Quarterly);
    assert_eq!((found.amount_kind, found.expected_amount), (AmountKind::Fixed, eur(19_990)));
    assert_eq!(found.price_change, Some(PriceChange { from: eur(18_750), to: eur(19_990), since: date(2026, 7, 15) }));
    assert_eq!(found.next_date, date(2027, 1, 15));
    assert!(found.is_reliable(), "{}", found.confidence);
}

#[test]
fn a_yearly_direct_debit_is_reliable_after_two_payments_a_payee_by_name_after_three() {
    let mut database = database();
    push(&mut database, debit("Allianz", "DE98ZZZ09999999999", "HAFT-7", -6_480, date(2025, 2, 1)));
    push(&mut database, debit("Allianz", "DE98ZZZ09999999999", "HAFT-7", -6_480, date(2026, 2, 2)));
    // Without a mandate: four years of the same amount.
    for (year, day) in [(2023, 10), (2024, 12), (2025, 11), (2026, 10)] {
        push(&mut database, tx("Hausrat Direkt", -11_900, date(year, 3, day)));
    }

    let found = series(&database, today());
    let by_name = |name: &str| found.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name}: {found:#?}"));

    let mandate = by_name("Allianz");
    assert_eq!((mandate.cadence, mandate.transactions.len()), (Cadence::Yearly, 2));
    assert!(mandate.is_reliable(), "{}", mandate.confidence);
    let named = by_name("Hausrat Direkt");
    assert_eq!(named.cadence, Cadence::Yearly);
    assert_eq!(named.transactions.len(), 4, "followed back four years");
    assert_eq!(named.next_date, date(2027, 3, 10));
    assert!(named.is_reliable(), "{}", named.confidence);

    // The last two years alone: listed, not relied on.
    database.transactions.retain(|tx| tx.booking_date >= date(2025, 1, 1));
    let found = series(&database, today());
    let named = found.iter().find(|s| s.name == "Hausrat Direkt").unwrap();
    assert_eq!(named.transactions.len(), 2);
    assert!(!named.is_reliable(), "{}", named.confidence);
}

#[test]
fn a_yearly_payment_drifting_by_a_few_days_is_expected_on_its_latest_day() {
    let mut database = database();
    for day in [date(2023, 1, 2), date(2024, 1, 8), date(2025, 1, 13), date(2026, 1, 19)] {
        push(&mut database, debit("Rundfunk", "DE98ZZZ09999999999", "RB-1", -22_032, day));
    }

    let found = only(&database, today());

    assert_eq!((found.cadence, found.transactions.len()), (Cadence::Yearly, 4));
    assert_eq!(found.next_date, date(2027, 1, 19));
    assert_eq!(found.status, SeriesStatus::Active);
}

#[test]
fn a_yearly_payment_due_soon_keeps_the_history_before_the_last_two_years() {
    let mut database = database();
    // 10 November 2024 lies more than 730 days before today: only one
    // payment in the last two years.
    for day in [date(2023, 11, 15), date(2024, 11, 10), date(2025, 11, 20)] {
        push(&mut database, by_iban("Kfz-Versicherung", TELEKOM_IBAN, -48_000, day));
    }

    let found = only(&database, today());

    assert_eq!((found.cadence, found.transactions.len()), (Cadence::Yearly, 3));
    assert_eq!(found.next_date, date(2026, 11, 20));
    assert!(found.is_reliable(), "{}", found.confidence);
}

#[test]
fn similar_purchases_a_year_apart_are_no_series() {
    let mut database = database();
    // Christmas shopping by name, of similar but not equal amounts.
    push(&mut database, tx("Galeria", -8_490, date(2024, 12, 12)));
    push(&mut database, tx("Galeria", -9_230, date(2025, 12, 18)));
    // And three Decembers at one online shop paid by transfer.
    for (year, minor) in [(2023, -12_000), (2024, -15_000), (2025, -13_500)] {
        push(&mut database, by_iban("Spielwaren Online", TELEKOM_IBAN, minor, date(year, 12, 12)));
    }

    assert_eq!(series(&database, today()), Vec::new());
}

#[test]
fn the_same_shop_at_irregular_intervals_is_no_series() {
    let mut database = database();
    let mut day = date(2023, 2, 1);
    for gap in [40, 95, 200, 365, 120, 60, 150, 30] {
        push(&mut database, tx("Friseur Schnitt", -2_500, day));
        day = day.add_days(gap);
    }

    assert_eq!(series(&database, today()), Vec::new());
}

#[test]
fn a_yearly_payment_that_stopped_before_the_last_two_years_isnt_listed() {
    let mut database = database();
    for year in [2023, 2024] {
        push(&mut database, debit("Altvertrag", "DE98ZZZ09999999999", "ALT-1", -5_000, date(year, 1, 10)));
    }

    assert_eq!(series(&database, today()), Vec::new());
}

#[test]
fn christmas_shopping_by_one_direct_debit_mandate_is_no_yearly_series() {
    let mut database = database();
    // A payment service debits every purchase by one mandate: about the
    // same each December, other amounts during the year.
    let paypal = |minor, day| debit("PayPal Europe", "LU96ZZZ0000000000000000058", "PP-4711", minor, day);
    for (minor, day) in [
        (-10_500, date(2022, 12, 10)),
        (-9_800, date(2023, 12, 12)),
        (-11_200, date(2024, 12, 11)),
        (-10_100, date(2025, 12, 9)),
    ] {
        push(&mut database, paypal(minor, day));
    }
    for (minor, day) in [
        (-2_500, date(2023, 3, 5)),
        (-4_990, date(2023, 8, 20)),
        (-1_999, date(2024, 5, 1)),
        (-3_450, date(2025, 6, 10)),
        (-6_000, date(2026, 4, 2)),
    ] {
        push(&mut database, paypal(minor, day));
    }

    assert_eq!(series(&database, today()), Vec::new());
}

#[test]
fn an_older_half_yearly_rhythm_doesnt_replace_a_yearly_series_paid_now() {
    let mut database = database();
    // Half-yearly until 2024, yearly since.
    for day in [
        date(2023, 1, 15),
        date(2023, 7, 15),
        date(2024, 1, 15),
        date(2024, 7, 15),
        date(2025, 1, 15),
        date(2026, 1, 15),
    ] {
        push(&mut database, debit("Sportverein", "DE98ZZZ09999999999", "SV-12", -6_000, day));
    }

    let found = only(&database, today());

    assert_eq!(found.cadence, Cadence::Yearly);
    assert_eq!((found.next_date, found.status), (date(2027, 1, 15), SeriesStatus::Active));
    assert!(found.is_reliable(), "{}", found.confidence);
}

#[test]
fn two_mandates_of_one_creditor_are_separate_series() {
    let mut database = database();
    // A car insurance paid yearly for four years, and a household
    // insurance of the same insurer and amount debited once.
    for year in 2023..=2026 {
        push(&mut database, debit("HUK-COBURG", "DE98ZZZ09999999999", "KFZ-1", -48_000, date(year, 3, 1)));
    }
    push(&mut database, debit("HUK-COBURG", "DE98ZZZ09999999999", "HAUS-2", -48_000, date(2025, 9, 1)));

    let found = only(&database, today());

    assert_eq!((found.cadence, found.transactions), (Cadence::Yearly, vec![1, 2, 3, 4]));
    assert_eq!(found.next_date, date(2027, 3, 1));
}

#[test]
fn a_cancelled_yearly_contract_is_no_longer_relied_on() {
    let mut database = database();
    // Paid three Decembers, none since December 2024.
    for year in 2022..=2024 {
        push(&mut database, by_iban("Zeitschrift Abo", TELEKOM_IBAN, -7_900, date(year, 12, 1)));
    }

    let analysis = Analysis::build(&database, today());
    let found = analysis.recurring(ReportScope::All).unwrap().series;

    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!((found[0].cadence, found[0].status), (Cadence::Yearly, SeriesStatus::PossiblyEnded));
    assert!(!found[0].is_reliable());
    let forecast = crate::reports::forecast::tests::current(&analysis, ReportScope::All).unwrap();
    assert!(forecast.due.iter().all(|payment| payment.name != "Zeitschrift Abo"), "{:#?}", forecast.due);
}

#[test]
fn a_detected_series_changed_to_a_new_amount_stays_one_series() {
    let mut database = database();
    for offset in 0..10 {
        push(&mut database, debit("Netflix", "DE98ZZZ09999999999", "NF-1", -1_299, monthly((2026, 1), offset, 5)));
    }
    let analysis = Analysis::build(&database, today());
    let latest: Vec<&Transaction> = database.transactions.iter().filter(|tx| tx.id == 10).collect();
    let proposal = analysis.recurring_proposal(&latest).unwrap();
    // The price goes up by a third from the next payment on.
    let manual = proposal.manual(Cadence::Monthly, eur(1_799), proposal.proposed_next(Cadence::Monthly, today()));
    database.set_manual_recurring(None, manual).unwrap();

    let found = only(&database, today());

    assert_eq!(found.transactions.len(), 10);
    assert_eq!(found.expected_amount, eur(1_799));
    assert!(found.manual.is_some());
}

#[test]
fn a_manual_series_takes_only_payments_of_about_its_amount() {
    let mut database = database();
    // One payee, two amounts: a monthly fee and a quarterly one.
    for offset in 0..4 {
        push(&mut database, tx("Musikschule", -4_000, monthly((2026, 7), offset, 1)));
    }
    push(&mut database, tx("Musikschule", -12_000, date(2026, 10, 15)));
    // Drifted beyond 15 % of the fee marked: no longer its payment.
    push(&mut database, tx("Musikschule", -4_800, date(2026, 11, 2)));

    mark(&mut database, &[5], Cadence::Quarterly);
    let found = series(&database, today());
    let marked = found.iter().find(|s| s.manual.is_some()).unwrap_or_else(|| panic!("{found:#?}"));

    assert_eq!(marked.transactions, [5], "{found:#?}");
    assert_eq!(marked.expected_amount, eur(12_000));
}

#[test]
fn a_payment_marked_as_recurring_is_reliable_and_due_after_one_payment() {
    let mut database = database();
    push(&mut database, tx("Putzfrau Anna", -12_000, date(2026, 10, 20)));
    push(&mut database, tx("Kfz Versicherung", -48_000, date(2026, 3, 1)));

    let proposal = mark(&mut database, &[1], Cadence::Monthly);
    assert_eq!((proposal.cadence, proposal.key.amount), (Cadence::Monthly, eur(12_000)), "a guess for one payment");
    mark(&mut database, &[2], Cadence::Yearly);
    assert!(database.report_settings().manual_recurring.iter().all(|manual| manual.next.is_none()));
    let analysis = Analysis::build(&database, today());
    let found = analysis.recurring(ReportScope::All).unwrap().series;

    assert_eq!(found.len(), 2, "{found:#?}");
    let cleaner = found.iter().find(|s| s.name == "Putzfrau Anna").unwrap();
    assert_eq!((cleaner.cadence, cleaner.next_date), (Cadence::Monthly, date(2026, 11, 20)));
    assert!(cleaner.is_reliable() && cleaner.manual.is_some());
    let insurance = found.iter().find(|s| s.name == "Kfz Versicherung").unwrap();
    assert_eq!((insurance.next_date, insurance.status), (date(2027, 3, 1), SeriesStatus::Active));
    assert_eq!(analysis.series_of_transaction(1).map(|s| s.key.clone()), Some(cleaner.key.clone()));
    let forecast = crate::reports::forecast::tests::current(&analysis, ReportScope::All).unwrap();
    assert!(
        forecast.due.iter().any(|p| p.name == "Putzfrau Anna" && p.date == date(2026, 11, 20)),
        "{:#?}",
        forecast.due
    );
    assert_eq!(analysis.recurring(ReportScope::All).unwrap().monthly_out, eur(12_000 + 4_000));
}

#[test]
fn a_marked_series_takes_later_payments_of_about_its_amount() {
    let mut database = database();
    push(&mut database, tx("Gärtner Weber", -8_000, date(2026, 9, 5)));
    mark_on(&mut database, &[1], Cadence::Monthly, date(2026, 9, 10));
    assert_eq!(database.report_settings().manual_recurring[0].next, None, "following the payments");
    // About the amount (5 % more), and a one-off far from it.
    push(&mut database, tx("Gärtner Weber", -8_400, date(2026, 10, 6)));
    push(&mut database, tx("Gärtner Weber", -25_000, date(2026, 10, 20)));

    let found = only(&database, today());

    assert_eq!(found.transactions, [1, 2]);
    assert_eq!((found.last_date, found.next_date), (date(2026, 10, 6), date(2026, 11, 6)));
    assert_eq!(found.expected_amount, eur(8_400), "the user's amount counts until a later payment");
    database.transactions.retain(|tx| tx.id == 1);
    assert_eq!(only(&database, today()).expected_amount, eur(8_000));
}

#[test]
fn a_marked_series_merges_with_the_detected_one_and_its_settings_win() {
    let mut database = database();
    for offset in 0..10 {
        push(&mut database, debit("Netflix", "DE98ZZZ09999999999", "NF-1", -1_299, monthly((2026, 1), offset, 5)));
    }
    let detected = only(&database, today());
    assert_eq!((detected.cadence, detected.next_date), (Cadence::Monthly, date(2026, 11, 5)));

    let analysis = Analysis::build(&database, today());
    let latest: Vec<&Transaction> = database.transactions.iter().filter(|tx| tx.id == 10).collect();
    let proposal = analysis.recurring_proposal(&latest).unwrap();
    assert_eq!((proposal.cadence, proposal.existing.as_ref()), (Cadence::Monthly, None), "the detected series");
    let manual = proposal.manual(Cadence::Monthly, eur(1_399), date(2026, 12, 5));
    assert_eq!(manual.next, Some(date(2026, 12, 5)), "not the date following the payments");
    database.set_manual_recurring(None, manual).unwrap();

    let merged = only(&database, today());
    assert_eq!(merged.transactions.len(), 10, "one series, not two");
    assert_eq!((merged.expected_amount, merged.next_date), (eur(1_399), date(2026, 12, 5)));
    assert_eq!(merged.confidence, 100);
    assert_eq!(merged.manual.as_ref().map(|m| m.cadence), Some(Cadence::Monthly));

    // Changing it keeps one; removing it restores what detection found.
    let edited = ManualRecurring { cadence: Cadence::BiMonthly, ..merged.manual.clone().unwrap() };
    database.set_manual_recurring(Some(&merged.key), edited).unwrap();
    assert_eq!(database.report_settings().manual_recurring.len(), 1);
    assert_eq!(only(&database, today()).cadence, Cadence::BiMonthly);
    assert!(database.remove_manual_recurring(&merged.key));
    assert_eq!(only(&database, today()), detected);
    assert!(!database.remove_manual_recurring(&merged.key));
}

#[test]
fn a_weak_series_marked_by_hand_is_relied_on_until_it_is_removed() {
    let mut database = database();
    push(&mut database, tx("ADAC", -9_400, date(2025, 3, 2)));
    push(&mut database, tx("ADAC", -9_400, date(2026, 3, 2)));
    let weak = only(&database, today());
    assert!(!weak.is_reliable());
    // Said not to be recurring, then marked: the decision goes.
    database.set_recurring_override(weak.key.clone(), Some(RecurringDecision::NotRecurring)).unwrap();
    assert!(series(&database, today()).is_empty());

    let proposal = mark(&mut database, &[1, 2], Cadence::Yearly);
    assert_eq!(proposal.cadence, Cadence::Yearly, "guessed from the two dates");
    assert!(database.recurring_overrides().is_empty());
    let marked = only(&database, today());
    assert!(marked.is_reliable() && marked.transactions.len() == 2);

    assert!(database.remove_manual_recurring(&marked.key));
    assert_eq!(only(&database, today()), weak);
}

#[test]
fn the_users_next_date_applies_until_a_payment_comes() {
    let mut database = database();
    push(&mut database, tx("Musikschule", -6_000, date(2026, 10, 8)));
    let analysis = Analysis::build(&database, today());
    let chosen: Vec<&Transaction> = database.transactions.iter().collect();
    let proposal = analysis.recurring_proposal(&chosen).unwrap();
    database.set_manual_recurring(None, proposal.manual(Cadence::Monthly, eur(6_000), date(2026, 12, 10))).unwrap();
    assert_eq!(only(&database, today()).next_date, date(2026, 12, 10));

    push(&mut database, tx("Musikschule", -6_000, date(2026, 12, 8)));
    let later = date(2026, 12, 9);
    let found = only(&database, later);
    assert_eq!(found.next_date, date(2027, 1, 8), "following the payment again");
}

#[test]
fn an_old_payment_marked_as_recurring_is_due_from_today_on() {
    let mut database = database();
    push(&mut database, tx("Verein", -3_000, date(2026, 6, 1)));
    let analysis = Analysis::build(&database, today());
    let chosen: Vec<&Transaction> = database.transactions.iter().collect();
    let proposal = analysis.recurring_proposal(&chosen).unwrap();

    assert_eq!(proposal.following(Cadence::Monthly), date(2026, 7, 1));
    assert_eq!(proposal.proposed_next(Cadence::Monthly, today()), date(2026, 12, 1));
    assert_eq!(proposal.proposed_next(Cadence::Quarterly, today()), date(2026, 12, 1));
    assert_eq!(proposal.proposed_next(Cadence::Yearly, today()), date(2027, 6, 1));
    let next = proposal.proposed_next(Cadence::Monthly, today());
    database.set_manual_recurring(None, proposal.manual(Cadence::Monthly, eur(3_000), next)).unwrap();
    let found = only(&database, today());
    assert_eq!((found.next_date, found.status), (date(2026, 12, 1), SeriesStatus::Active));
}

#[test]
fn a_proposal_needs_one_payee_in_one_direction() {
    let mut database = database();
    push(&mut database, tx("Laden A", -1_000, date(2026, 10, 1)));
    push(&mut database, tx("Laden B", -1_000, date(2026, 10, 2)));
    push(&mut database, tx("Laden A", 1_000, date(2026, 10, 3)));
    push(&mut database, tx("", -1_000, date(2026, 10, 4)));
    let analysis = Analysis::build(&database, today());
    let pick =
        |ids: &[u64]| -> Vec<&Transaction> { database.transactions.iter().filter(|tx| ids.contains(&tx.id)).collect() };

    assert_eq!(analysis.recurring_proposal(&pick(&[1, 2])), Err(ProposalError::Mixed));
    assert_eq!(analysis.recurring_proposal(&pick(&[1, 3])), Err(ProposalError::Mixed), "money in and out");
    assert_eq!(analysis.recurring_proposal(&pick(&[4])), Err(ProposalError::NoPayee));
    assert_eq!(analysis.recurring_proposal(&[]), Err(ProposalError::NoPayee));
    assert!(analysis.recurring_proposal(&pick(&[1])).is_ok());
}

#[test]
fn invalid_or_unknown_marked_series_are_refused() {
    let mut database = database();
    let key = SeriesKey { payee: PayeeKey::Name("verein".to_string()), direction: Direction::Out, amount: eur(3_000) };
    let manual =
        ManualRecurring { key: key.clone(), cadence: Cadence::Monthly, next: None, transaction: 1, earlier: vec![] };
    let invalid = ManualRecurring {
        key: SeriesKey { payee: PayeeKey::Name("Verein GmbH".to_string()), ..key.clone() },
        ..manual.clone()
    };
    assert_eq!(database.set_manual_recurring(None, invalid), Err(ReportDataError::InvalidSeries));
    assert_eq!(database.set_manual_recurring(Some(&key), manual.clone()), Err(ReportDataError::UnknownSeries));
    database.set_manual_recurring(None, manual.clone()).unwrap();
    // Marking the same series again replaces it.
    let again = ManualRecurring { key: SeriesKey { amount: eur(3_100), ..key }, ..manual };
    database.set_manual_recurring(None, again.clone()).unwrap();
    assert_eq!(database.report_settings().manual_recurring, [again]);
}

#[test]
fn a_savings_plan_is_no_fixed_cost() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, by_iban("Trade Republic", TELEKOM_IBAN, -50_000, monthly((2026, 6), offset, 5)));
    }

    let report = Analysis::build(&database, today()).recurring(ReportScope::All).unwrap();

    assert_eq!(report.monthly_out, eur(0), "money saved, as every other figure counts it");
    assert_eq!(report.monthly_saved, eur(50_000));
    assert!(report.series.iter().all(|series| series.saving), "listed on its own");
}
