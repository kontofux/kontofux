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

// Which payments to come the outlook counts: each once, none forgotten.
// Calendar months, Monday 16 November 2026: the outlook covers November and
// December.

use super::*;
use crate::reports::{Analysis, Outlook, PeriodMode, ReportScope};
use crate::{
    AccountType, Availability, BackendId, BankAccount, BankExtras, BookingStatus, CollectivePayment, ConnectionKind,
    FinTsPinTan, HeldItems, HeldStandingOrder, HeldTransfer, LinkDecision, ListedSuspension, PaymentDraft,
    PaymentOutcome, PaymentRules, ReadHeldOrders,
};

pub(in crate::reports) const GIRO: u64 = 1;
pub(in crate::reports) const SAVINGS: u64 = 2;
pub(in crate::reports) const SAVINGS_IBAN: &str = "DE02120300000000202051";
const GIRO_IBAN: &str = "DE02500105170137075030";
pub(in crate::reports) const LANDLORD: &str = "AT611904300234573201";
pub(super) const CLUB: &str = "NL91ABNA0417164300";

pub(in crate::reports) const TODAY: Date = Date::new(2026, 11, 16).unwrap();

pub(in crate::reports) fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

pub(super) fn nov(day: u32) -> Date {
    date(2026, 11, day)
}

pub(super) fn dec(day: u32) -> Date {
    date(2026, 12, day)
}

pub(in crate::reports) fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// `hour` o'clock UTC on `day`.
pub(in crate::reports) fn at(day: Date, hour: i64) -> Timestamp {
    Timestamp(day.day_number() * 86_400 + hour * 3_600)
}

/// Links `account` to a new connection whose bank was asked at `read`.
pub(in crate::reports) fn link(database: &mut Database, account: u64, iban: &str, read: Timestamp) {
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "10000000".to_string(),
        bic: None,
        server_url: "https://fints.example.invalid/".to_string(),
        user_id: format!("user-{account}"),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let backend = BackendId::new("test").unwrap();
    let connection = database.add_bank_connection(format!("Bank {account}"), kind, backend, None);
    let remote = BankAccount { iban: Some(iban.to_string()), currency: Some(Currency::EUR), ..BankAccount::default() };
    database.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
    synced(database, account, read);
}

fn synced(database: &mut Database, account: u64, read: Timestamp) {
    database.account_links.iter_mut().find(|link| link.account_id == account).unwrap().last_sync = Some(read);
}

/// A checking account with 2,000 €, read this morning, and a savings account.
pub(in crate::reports) fn world() -> Database {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(200_000));
    database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(1_000_000));
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    link(&mut database, GIRO, GIRO_IBAN, at(TODAY, 6));
    // The first entry: before it nobody could say what was paid.
    entry(&mut database, "Anfang", None, -100, date(2026, 1, 5));
    database
}

pub(in crate::reports) fn add(database: &mut Database, mut tx: Transaction) -> u64 {
    tx.id = database.transactions.len() as u64 + 1;
    database.transactions.push(tx);
    database.transactions.len() as u64
}

pub(in crate::reports) fn tx(name: &str, iban: Option<&str>, minor: i64, day: Date) -> Transaction {
    Transaction {
        account_id: GIRO,
        counterparty: name.to_string(),
        counterparty_iban: iban.map(str::to_owned),
        amount: eur(minor),
        booking_date: day,
        status: BookingStatus::Booked,
        ..Transaction::default()
    }
}

pub(super) fn entry(database: &mut Database, name: &str, iban: Option<&str>, minor: i64, day: Date) -> u64 {
    add(database, tx(name, iban, minor, day))
}

/// The rent of 950 € on the 1st of March to November.
fn rent(database: &mut Database) {
    for month in 3..=11 {
        entry(database, "Hausverwaltung", Some(LANDLORD), -95_000, date(2026, month, 1));
    }
}

pub(in crate::reports) fn payment(name: &str, iban: &str, minor: i64) -> HeldPayment {
    HeldPayment {
        payee_name: name.to_string(),
        payee_iban: iban.to_string(),
        payee_bic: None,
        amount: eur(minor),
        purpose: "Test".to_string(),
        end_to_end_reference: None,
    }
}

fn monthly(day: u8) -> StandingOrderSchedule {
    StandingOrderSchedule {
        period: StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: day,
        first_execution: None,
        last_execution: None,
    }
}

fn listed(payment: HeldPayment, schedule: StandingOrderSchedule) -> ListedStandingOrder {
    ListedStandingOrder {
        payment,
        schedule,
        suspension: None,
        change: Availability::Offered,
        suspend: Availability::Offered,
        delete: Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    }
}

pub(in crate::reports) fn scheduled(payment: HeldPayment, day: Date) -> ListedTransfer {
    ListedTransfer {
        payment,
        execution_date: day,
        change: Availability::Offered,
        delete: Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    }
}

pub(in crate::reports) fn store(database: &mut Database, account: u64, items: HeldItems, read: Timestamp) {
    let read = ReadHeldOrders { items, at: read, day: date_of(read), cut_short: false, left_out: 0 };
    assert_eq!(database.store_held_orders(account, read), crate::HeldStored::Stored);
}

/// One the bank says isn't all.
fn store_incomplete(database: &mut Database, items: HeldItems, read: Timestamp) {
    let read = ReadHeldOrders { items, at: read, day: date_of(read), cut_short: true, left_out: 0 };
    assert_eq!(database.store_held_orders(GIRO, read), crate::HeldStored::Stored);
}

fn standing(orders: Vec<ListedStandingOrder>) -> HeldItems {
    HeldItems::StandingOrders(orders)
}

pub(super) fn transfers(transfers: Vec<ListedTransfer>) -> HeldItems {
    HeldItems::ScheduledTransfers(transfers)
}

/// Sends an order from `account`, with the given outcome; its id.
fn send_from(
    database: &mut Database,
    account: u64,
    kind: PaymentOrderKind,
    payment: &HeldPayment,
    day: Option<Date>,
    sent: Timestamp,
    (state, instant_status): (PaymentOrderState, Option<InstantStatus>),
) -> u64 {
    let draft = PaymentDraft {
        account_id: account,
        kind: PaymentOrderKind::Transfer,
        payee_name: payment.payee_name.clone(),
        payee_iban: payment.payee_iban.clone(),
        payee_bic: None,
        amount: payment.amount,
        purpose: payment.purpose.clone(),
        end_to_end_reference: payment.end_to_end_reference.clone(),
        requested_execution_date: day,
    };
    let rules = PaymentRules { today: date_of(sent), instant_transfers: true, dated_transfers: true };
    let number = database.payment_orders.len();
    let order = PaymentOrder::validate_draft(&draft, rules, || format!("KFX{number:024X}"), sent).unwrap();
    let id = database.add_payment_order(order.with_kind_for_tests(kind, account), sent).unwrap();
    if state != PaymentOrderState::Sending {
        let outcome = PaymentOutcome {
            state,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status,
            extras: BankExtras::default(),
        };
        database.record_payment_outcome(id, outcome, sent).unwrap();
    }
    id
}

pub(super) fn send(
    database: &mut Database,
    kind: PaymentOrderKind,
    payment: &HeldPayment,
    day: Option<Date>,
    sent: Timestamp,
    outcome: PaymentOrderState,
) -> u64 {
    send_from(database, GIRO, kind, payment, day, sent, (outcome, None))
}

pub(super) const ACCEPTED: PaymentOrderState = PaymentOrderState::Accepted;
const UNKNOWN: PaymentOrderState = PaymentOrderState::Unknown;

pub(in crate::reports) fn outlook(database: &Database, today: Date, scope: ReportScope) -> Outlook {
    let outlook = Analysis::build(database, today).outlook(scope).unwrap().expect("a checking account");
    // Whatever else is tested: the figures follow from the payments.
    let paid: i128 = outlook.payments.iter().map(|payment| i128::from(payment.amount.minor())).sum();
    if outlook.everyday_from.is_none() {
        let now = i128::from(database.account(GIRO).unwrap().balance.minor());
        if scope == ReportScope::Account(GIRO) {
            let pending: i128 = database
                .transactions
                .iter()
                .filter(|tx| tx.account_id == GIRO && tx.status == BookingStatus::Pending)
                .filter(|tx| tx.booking_date <= outlook.periods[0].end)
                .map(|tx| i128::from(tx.amount.minor()))
                .sum();
            assert_eq!(i128::from(outlook.periods[1].expected_end.minor()), now + pending + paid);
        }
    }
    outlook
}

/// What the current account pays from `today` on: day, minor units, whether
/// it is sure.
fn coming_on(database: &Database, today: Date) -> Vec<(Date, i64, Certainty)> {
    let outlook = outlook(database, today, ReportScope::Account(GIRO));
    outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor(), payment.certainty)).collect()
}

/// As [`coming_on`], if all is sure.
pub(super) fn sure_on(database: &Database, today: Date) -> Vec<(Date, i64)> {
    let sure = |(day, amount, certainty)| {
        assert_eq!(certainty, Certainty::Expected, "{day:?} {amount}");
        (day, amount)
    };
    coming_on(database, today).into_iter().map(sure).collect()
}

pub(super) fn sure(database: &Database) -> Vec<(Date, i64)> {
    sure_on(database, TODAY)
}

/// As [`coming_on`] today, if all follows from orders of unknown outcome.
fn in_doubt(database: &Database) -> Vec<(Date, i64)> {
    let in_doubt = |(day, amount, certainty)| {
        assert_eq!(certainty, Certainty::OutcomeUnknown, "{day:?} {amount}");
        (day, amount)
    };
    coming_on(database, TODAY).into_iter().map(in_doubt).collect()
}

// Entries against what was ordered.

#[test]
fn a_listed_transfer_counts_until_an_entry_is_it() {
    let transfer = scheduled(payment("Verein", CLUB, 5_000), nov(16));
    let with = |change: &dyn Fn(&mut Transaction)| {
        let mut database = world();
        store(&mut database, GIRO, transfers(vec![transfer.clone()]), at(nov(10), 6));
        let mut booked = tx("Verein", Some(CLUB), -5_000, nov(16));
        change(&mut booked);
        add(&mut database, booked);
        sure(&database).len()
    };
    let mut without = world();
    store(&mut without, GIRO, transfers(vec![transfer.clone()]), at(nov(10), 6));
    assert_eq!(sure(&without), [(nov(16), -5_000)]);

    assert_eq!(with(&|_| {}), 0, "payee and amount");
    assert_eq!(with(&|tx| tx.status = BookingStatus::Pending), 0, "a pending one is it too");
    assert_eq!(with(&|tx| tx.counterparty_iban = None), 0, "the name where the bank gives no IBAN");
    assert_eq!(with(&|tx| tx.booking_date = nov(15)), 0, "booked a day early");
    assert_eq!(with(&|tx| tx.booking_date = nov(14)), 1, "two days early is another payment");
    assert_eq!(with(&|tx| tx.amount = eur(-5_001)), 1, "another amount");
    assert_eq!(with(&|tx| tx.amount = eur(5_000)), 1, "money in");
    assert_eq!(with(&|tx| tx.amount = Money::from_minor(-5_000, Currency::new("USD").unwrap())), 1, "dollars");
    assert_eq!(with(&|tx| tx.counterparty_iban = Some(LANDLORD.to_string())), 1, "the same name elsewhere");
    assert_eq!(with(&|tx| tx.account_id = SAVINGS), 1, "another account's entry");
}

#[test]
fn an_entry_without_the_reference_is_a_payment_for_five_days() {
    let open = |booked: Date, reference: Option<&str>| {
        let mut database = world();
        let mut ordered = payment("Verein", CLUB, 5_000);
        ordered.end_to_end_reference = Some("RECHNUNG-7".to_string());
        store(&mut database, GIRO, transfers(vec![scheduled(ordered, nov(6))]), at(nov(2), 6));
        let mut booked = tx("Verein", Some(CLUB), -5_000, booked);
        booked.end_to_end_reference = reference.map(str::to_owned);
        add(&mut database, booked);
        sure(&database).len()
    };
    assert_eq!(open(nov(11), None), 0);
    assert_eq!(open(nov(12), None), 1);
    assert_eq!(open(nov(12), Some("RECHNUNG-7")), 0, "its reference tells it longer");
    assert_eq!(open(nov(12), Some("RECHNUNG-8")), 1);
}

#[test]
fn one_entry_is_one_of_two_equal_payments() {
    let mut database = world();
    let transfer = scheduled(payment("Verein", CLUB, 5_000), nov(16));
    store(&mut database, GIRO, transfers(vec![transfer.clone(), transfer]), at(nov(10), 6));
    assert_eq!(sure(&database), [(nov(16), -5_000), (nov(16), -5_000)]);
    entry(&mut database, "Verein", Some(CLUB), -5_000, nov(16));
    assert_eq!(sure(&database), [(nov(16), -5_000)]);
    entry(&mut database, "Verein", Some(CLUB), -5_000, nov(16));
    assert_eq!(sure(&database), []);
}

#[test]
fn a_users_reference_on_two_payments_needs_the_amount() {
    let mut database = world();
    let with_reference = |amount| {
        let mut payment = payment("Verein", CLUB, amount);
        payment.end_to_end_reference = Some("MITGLIED 12".to_string());
        scheduled(payment, nov(16))
    };
    store(&mut database, GIRO, transfers(vec![with_reference(5_000), with_reference(7_000)]), at(nov(10), 6));
    let mut booked = tx("Verein", Some(CLUB), -7_000, nov(16));
    booked.end_to_end_reference = Some("MITGLIED 12".to_string());
    add(&mut database, booked);
    assert_eq!(sure(&database), [(nov(16), -5_000)]);
}

#[test]
fn a_transfer_whose_day_passed_is_waited_for_fifteen_days() {
    let mut database = world();
    store(
        &mut database,
        GIRO,
        transfers(vec![
            scheduled(payment("Verein", CLUB, 5_000), nov(1)),
            scheduled(payment("Verein", CLUB, 6_000), date(2026, 10, 31)),
        ]),
        at(date(2026, 10, 20), 6),
    );
    assert_eq!(sure(&database), [(nov(1), -5_000)]);
    let outlook = outlook(&database, TODAY, ReportScope::Account(GIRO));
    assert_eq!(outlook.days[0].expected, eur(195_000), "it counts today");
}

// Standing orders.

#[test]
fn a_standing_order_counts_on_its_days_and_takes_the_place_of_its_series() {
    let mut database = world();
    rent(&mut database);
    assert_eq!(sure(&database), [(dec(1), -95_000)], "the recurring payment, as no list was read");

    let order = |minor| listed(payment("Hausverwaltung", LANDLORD, minor), monthly(1));
    for (minor, expected) in [
        (95_000, vec![(dec(1), -95_000)]),
        // It paid 950 € in November: no late payment of 1,000 €.
        (100_000, vec![(dec(1), -100_000)]),
        // Too far apart to be the same: also the November one is missing.
        (50_000, vec![(nov(1), -50_000), (dec(1), -95_000), (dec(1), -50_000)]),
    ] {
        let mut database = database.clone();
        store(&mut database, GIRO, standing(vec![order(minor)]), at(TODAY, 6));
        let mut coming = sure(&database);
        coming.sort_unstable();
        assert_eq!(coming, expected);
    }
}

#[test]
fn a_standing_order_is_no_series_of_another_payee_rhythm_or_direction() {
    let mut database = world();
    rent(&mut database);
    let count = |order: ListedStandingOrder| {
        let mut database = database.clone();
        store(&mut database, GIRO, standing(vec![order]), at(TODAY, 6));
        sure(&database).len()
    };
    let from_december = StandingOrderSchedule { first_execution: Some(dec(1)), ..monthly(1) };
    assert_eq!(count(listed(payment("Hausverwaltung", CLUB, 95_000), from_december)), 2, "another account of theirs");
    let quarterly = StandingOrderSchedule { cycle: 3, first_execution: Some(date(2026, 9, 1)), ..monthly(1) };
    assert_eq!(count(listed(payment("Hausverwaltung", LANDLORD, 95_000), quarterly)), 2, "another rhythm");
}

#[test]
fn of_two_alike_only_one_gives_way() {
    let mut database = world();
    rent(&mut database);
    for month in 3..=11 {
        entry(&mut database, "Hausverwaltung", Some(LANDLORD), -30_000, date(2026, month, 5));
    }
    let garage = |minor| listed(payment("Hausverwaltung", LANDLORD, minor), monthly(5));
    store(&mut database, GIRO, standing(vec![garage(31_000)]), at(TODAY, 6));
    assert_eq!(sure(&database), [(dec(1), -95_000), (dec(5), -31_000)]);
    let mut second = garage(30_000);
    second.schedule.first_execution = Some(dec(5));
    store(&mut database, GIRO, standing(vec![garage(31_000), second]), at(TODAY, 6));
    let mut coming = sure(&database);
    coming.sort_unstable();
    assert_eq!(coming, [(dec(1), -95_000), (dec(5), -31_000), (dec(5), -30_000)]);
}

#[test]
fn a_series_counts_until_a_later_standing_order_begins() {
    let mut database = world();
    rent(&mut database);
    let schedule = StandingOrderSchedule { first_execution: Some(date(2027, 1, 1)), ..monthly(1) };
    store(&mut database, GIRO, standing(vec![listed(payment("H", LANDLORD, 95_000), schedule)]), at(TODAY, 6));
    assert_eq!(sure(&database), [(dec(1), -95_000)], "the December rent is paid some other way");
    let january = date(2026, 12, 16);
    let coming: Vec<Date> = sure_on(&database, january).into_iter().map(|(day, _)| day).collect();
    assert_eq!(coming.iter().filter(|day| **day == date(2027, 1, 1)).count(), 1, "{coming:?}");
}

#[test]
fn a_booked_execution_is_not_paid_again_and_the_next_one_is() {
    let mut database = world();
    store(&mut database, GIRO, standing(vec![listed(payment("Verein", CLUB, 5_000), monthly(16))]), at(nov(2), 6));
    assert_eq!(sure(&database), [(nov(16), -5_000), (dec(16), -5_000)]);
    entry(&mut database, "Verein", Some(CLUB), -5_000, nov(16));
    assert_eq!(sure(&database), [(dec(16), -5_000)]);
}

#[test]
fn executions_before_the_accounts_first_entry_are_not_late() {
    let mut database = world();
    database.transactions.retain(|_| false);
    entry(&mut database, "Laden", None, -500, nov(12));
    let order = |day| listed(payment("Verein", CLUB, 5_000), monthly(day));
    store(&mut database, GIRO, standing(vec![order(10), order(13)]), at(TODAY, 6));
    assert_eq!(sure(&database), [(nov(13), -5_000), (dec(10), -5_000), (dec(13), -5_000)]);
}

#[test]
fn an_execution_at_the_months_end_may_be_booked_on_the_banking_day_before() {
    // 31 January 2027 is a Sunday.
    let friday = date(2027, 1, 29);
    let mut database = world();
    let days = |database: &Database| -> Vec<Date> { sure_on(database, friday).iter().map(|(day, _)| *day).collect() };
    for (execution_day, settled) in [(99, true), (30, false)] {
        let order = listed(payment("Verein", CLUB, 5_000), monthly(execution_day));
        store(&mut database, GIRO, standing(vec![order]), at(friday, 6));
        let mut database = database.clone();
        assert_eq!(days(&database).len(), 2);
        entry(&mut database, "Verein", Some(CLUB), -5_000, if settled { friday } else { date(2027, 1, 28) });
        assert_eq!(days(&database).len(), if settled { 1 } else { 2 }, "day {execution_day}");
    }
}

#[test]
fn weekly_orders_and_the_turn_of_the_year() {
    let today = date(2026, 12, 28);
    let mut database = world();
    let weekly = StandingOrderSchedule {
        period: StandingOrderPeriod::Weekly,
        cycle: 2,
        execution_day: 5,
        first_execution: Some(date(2026, 12, 18)),
        last_execution: Some(date(2027, 1, 20)),
    };
    let orders =
        vec![listed(payment("Verein", CLUB, 1_000), weekly), listed(payment("Haus", LANDLORD, 2_000), monthly(30))];
    store(&mut database, GIRO, standing(orders), at(today, 6));
    synced(&mut database, GIRO, at(today, 6));
    let coming = sure_on(&database, today);
    assert_eq!(
        coming,
        [
            (date(2026, 12, 18), -1_000),
            (date(2026, 12, 30), -2_000),
            (date(2027, 1, 1), -1_000),
            (date(2027, 1, 15), -1_000),
            (date(2027, 1, 30), -2_000),
        ],
        "not on 29 January: its last execution is before"
    );
    // The February one is on the 28th.
    let february = sure_on(&database, date(2027, 2, 2));
    assert!(february.contains(&(date(2027, 2, 28), -2_000)), "{february:?}");
}

#[test]
fn a_rhythm_without_a_known_start_goes_on_from_its_latest_payment() {
    let mut database = world();
    let every_other = StandingOrderSchedule { cycle: 2, ..monthly(20) };
    store(&mut database, GIRO, standing(vec![listed(payment("Verein", CLUB, 5_000), every_other)]), at(TODAY, 6));
    assert_eq!(sure(&database), [(nov(20), -5_000)], "the careful side: the next possible day");
    entry(&mut database, "Verein", Some(CLUB), -5_000, date(2026, 10, 20));
    assert_eq!(sure(&database), [(dec(20), -5_000)]);
}

#[test]
fn past_payments_of_a_standing_order_are_no_everyday_spending() {
    let mut database = world();
    database.transactions.retain(|_| false);
    for month in 8..=10 {
        let days = i64::from(date(2026, month, 1).days_in_month());
        for day in 1..=days {
            let name = format!("Laden {month} {day}");
            entry(&mut database, &name, None, -1_000, date(2026, month, day as u32));
        }
    }
    // Every other month: too few to be found as a recurring payment.
    entry(&mut database, "Verein", Some(CLUB), -62_000, date(2026, 8, 20));
    entry(&mut database, "Verein", Some(CLUB), -62_000, date(2026, 10, 20));
    let last_day = |database: &Database| outlook(database, TODAY, ReportScope::Account(GIRO)).periods[1].expected_end;
    let everyday = 45 * 1_000;
    assert_eq!(last_day(&database), eur(200_000 - 45 * 3_000), "30 € a day in two of the three months");
    let every_other = StandingOrderSchedule { cycle: 2, first_execution: Some(date(2026, 8, 20)), ..monthly(20) };
    store(&mut database, GIRO, standing(vec![listed(payment("Verein", CLUB, 62_000), every_other)]), at(TODAY, 6));
    assert_eq!(last_day(&database), eur(200_000 - everyday - 62_000), "10 € a day, and the one of 20 December");
}

// Suspended ones.

fn suspended(
    from: Option<Date>,
    end: Option<StandingOrderSuspension>,
    yearly: bool,
    amount: Option<Money>,
) -> Database {
    let mut database = world();
    rent(&mut database);
    let order = ListedStandingOrder {
        suspension: Some(ListedSuspension { yearly, from, end, amount }),
        ..listed(payment("Hausverwaltung", LANDLORD, 95_000), monthly(1))
    };
    store(&mut database, GIRO, standing(vec![order]), at(nov(10), 6));
    database
}

#[test]
fn a_suspension_leaves_out_its_executions_only() {
    use StandingOrderSuspension::{Executions, Until};
    let rents = |database: &Database, today: Date| {
        let first = |(day, _): &(Date, i64)| *day > today;
        sure_on(database, today).into_iter().filter(first).collect::<Vec<_>>()
    };
    let january = date(2027, 1, 1);
    let once = suspended(None, Some(Executions(1)), false, None);
    assert_eq!(rents(&once, TODAY), [], "the series doesn't take its place");
    assert_eq!(rents(&once, dec(10)), [(january, -95_000)], "counted from when the list was read");
    let twice = suspended(None, Some(Executions(2)), false, None);
    assert_eq!(rents(&twice, dec(10)), []);

    let until = suspended(Some(nov(20)), Some(Until(dec(1))), false, None);
    assert_eq!(rents(&until, TODAY), []);
    assert_eq!(rents(&until, dec(10)), [(january, -95_000)]);
    let before = suspended(Some(nov(20)), Some(Until(nov(30))), false, None);
    assert_eq!(rents(&before, TODAY), [(dec(1), -95_000)]);
    let later = suspended(Some(dec(2)), Some(Until(dec(31))), false, None);
    assert_eq!(rents(&later, TODAY), [(dec(1), -95_000)], "it hasn't begun");

    let less = suspended(None, Some(Executions(1)), false, Some(eur(40_000)));
    assert_eq!(rents(&less, TODAY), [(dec(1), -40_000)], "another amount instead");
    let dollars = Some(Money::from_minor(1, Currency::new("USD").unwrap()));
    let unreadable = suspended(None, Some(Executions(1)), false, dollars);
    assert_eq!(rents(&unreadable, TODAY), [(dec(1), -95_000)]);
}

#[test]
fn a_yearly_suspension_comes_again() {
    use StandingOrderSuspension::Until;
    let december = |yearly| {
        let database = suspended(Some(date(2025, 11, 15)), Some(Until(date(2026, 1, 15))), yearly, None);
        sure_on(&database, dec(10)).iter().filter(|(day, _)| *day > dec(10)).count()
    };
    assert_eq!(december(true), 0, "over New Year too");
    assert_eq!(december(false), 1);
}

#[test]
fn a_suspension_of_unknown_length_counts_everything_and_says_so() {
    let database = suspended(Some(nov(12)), None, false, None);
    let coming = coming_on(&database, TODAY);
    assert_eq!(coming, [(dec(1), -95_000, Certainty::SuspensionUnclear)]);
}

// Transfers against recurring payments.

#[test]
fn a_transfer_replaces_one_payment_of_a_series_only_if_it_may_be_it() {
    let mut database = world();
    rent(&mut database);
    let count = |name: &str, iban: &str, minor: i64, day: Date| {
        let mut database = database.clone();
        store(&mut database, GIRO, transfers(vec![scheduled(payment(name, iban, minor), day)]), at(TODAY, 6));
        sure(&database).len()
    };
    assert_eq!(count("Hausverwaltung", LANDLORD, 95_000, nov(30)), 1);
    assert_eq!(count("Hausverwaltung", LANDLORD, 100_000, dec(2)), 1, "about the amount");
    assert_eq!(count("Hausverwaltung", LANDLORD, 5_000, nov(30)), 2, "a small one to the landlord isn't the rent");
    assert_eq!(count("Verein", CLUB, 95_000, nov(30)), 2, "another payee");
    assert_eq!(count("Hausverwaltung", LANDLORD, 95_000, dec(17)), 2, "too far from its day");

    let mut database = database.clone();
    store(
        &mut database,
        GIRO,
        transfers(vec![scheduled(payment("Hausverwaltung", LANDLORD, 95_000), dec(1))]),
        at(TODAY, 6),
    );
    let coming = sure_on(&database, dec(1).add_days(-1));
    assert_eq!(coming, [(dec(1), -95_000)]);
    let january = sure_on(&database, dec(1));
    assert_eq!(january, [(dec(1), -95_000), (date(2027, 1, 1), -95_000)], "only the one payment");
}

// Lists.

#[test]
fn an_incomplete_list_leaves_the_series_it_does_not_show() {
    let mut database = world();
    rent(&mut database);
    store_incomplete(&mut database, standing(vec![]), at(TODAY, 6));
    assert_eq!(sure(&database), [(dec(1), -95_000)]);
    let lists = outlook(&database, TODAY, ReportScope::All).lists;
    assert_eq!(lists.len(), 1);
    assert_eq!((lists[0].account, lists[0].kind, lists[0].at), (GIRO, HeldKind::StandingOrders, at(TODAY, 6)));
    assert!(!lists[0].complete && !lists[0].outdated);
    database.outdate_held_orders(GIRO, HeldKind::StandingOrders);
    assert!(outlook(&database, TODAY, ReportScope::All).lists[0].outdated);
    assert_eq!(outlook(&database, TODAY, ReportScope::Account(GIRO)).lists.len(), 1);
}

#[test]
fn a_transfer_among_the_accounts_is_left_out_and_one_to_savings_is_not() {
    let mut database = world();
    let second = database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(10_000));
    let iban = "FR1420041010050500013M02606";
    database.account_mut(second).unwrap().iban = Some(iban.to_string());
    let orders = vec![
        listed(payment("Ich", iban, 20_000), monthly(20)),
        listed(payment("Ich", SAVINGS_IBAN, 30_000), monthly(20)),
    ];
    store(&mut database, GIRO, standing(orders), at(TODAY, 6));
    let amounts = |scope| -> Vec<i64> {
        outlook(&database, TODAY, scope).payments.iter().map(|payment| payment.amount.minor()).collect()
    };
    assert_eq!(amounts(ReportScope::All), [-30_000, -30_000]);
    let mut alone = amounts(ReportScope::Account(GIRO));
    alone.sort_unstable();
    assert_eq!(alone, [-30_000, -30_000, -20_000, -20_000]);
}

#[test]
fn an_order_in_another_currency_is_left_out() {
    let mut database = world();
    let dollars = HeldPayment {
        amount: Money::from_minor(5_000, Currency::new("USD").unwrap()),
        ..payment("Verein", CLUB, 5_000)
    };
    store(&mut database, GIRO, transfers(vec![scheduled(dollars, nov(20))]), at(TODAY, 6));
    assert_eq!(sure(&database), []);
}

// Orders sent since a list was read.

#[test]
fn a_dated_transfer_counts_from_when_it_was_sent() {
    let club = payment("Verein", CLUB, 5_000);
    let with = |state: PaymentOrderState| {
        let mut database = world();
        send(&mut database, PaymentOrderKind::Transfer, &club, Some(dec(3)), at(TODAY, 5), state);
        database
    };
    assert_eq!(sure(&with(ACCEPTED)), [(dec(3), -5_000)]);
    assert_eq!(in_doubt(&with(UNKNOWN)), [(dec(3), -5_000)]);
    assert_eq!(in_doubt(&with(PaymentOrderState::Sending)), [(dec(3), -5_000)]);
    let rejected = PaymentOrderState::Rejected { reason: None };
    assert_eq!(sure(&with(rejected)), []);
}

#[test]
fn a_dated_transfer_on_the_list_counts_once() {
    let club = payment("Verein", CLUB, 5_000);
    for state in [ACCEPTED, UNKNOWN] {
        let mut database = world();
        send(&mut database, PaymentOrderKind::Transfer, &club, Some(dec(3)), at(nov(10), 6), state);
        store(&mut database, GIRO, transfers(vec![scheduled(club.clone(), dec(3))]), at(TODAY, 6));
        assert_eq!(sure(&database), [(dec(3), -5_000)]);
        // A second one, sent since.
        send(&mut database, PaymentOrderKind::Transfer, &club, Some(dec(3)), at(TODAY, 7), ACCEPTED);
        assert_eq!(sure(&database), [(dec(3), -5_000), (dec(3), -5_000)]);
    }
}

#[test]
fn a_list_read_later_decides_about_a_transfer_in_doubt_only() {
    let club = payment("Verein", CLUB, 5_000);
    let with = |state: PaymentOrderState, day: Date, complete: bool| {
        let mut database = world();
        send(&mut database, PaymentOrderKind::Transfer, &club, Some(day), at(nov(10), 6), state);
        if complete {
            store(&mut database, GIRO, transfers(vec![]), at(TODAY, 6));
        } else {
            store_incomplete(&mut database, transfers(vec![]), at(TODAY, 6));
        }
        coming_on(&database, TODAY).len()
    };
    assert_eq!(with(UNKNOWN, dec(3), true), 0, "the bank doesn't have it");
    assert_eq!(with(UNKNOWN, dec(3), false), 1, "it may be among those not shown");
    assert_eq!(with(UNKNOWN, nov(16), true), 1, "banks drop it on its day");
    assert_eq!(with(ACCEPTED, dec(3), true), 1, "accepted: until it is booked");
    assert_eq!(with(ACCEPTED, nov(13), true), 1);
}

#[test]
fn an_accepted_transfer_ends_with_its_booking_or_after_fifteen_days() {
    let mut database = world();
    let club = payment("Verein", CLUB, 5_000);
    let order = send(&mut database, PaymentOrderKind::Transfer, &club, Some(nov(20)), at(nov(10), 6), ACCEPTED);
    assert_eq!(sure_on(&database, dec(5)), [(nov(20), -5_000)]);
    assert_eq!(sure_on(&database, dec(6)), []);
    // Found to be booked by an entry that gives no payee.
    let booked = entry(&mut database, "", None, -5_000, nov(23));
    assert_eq!(sure_on(&database, nov(24)).len(), 1);
    let stored = database.payment_orders.iter_mut().find(|stored| stored.id() == order).unwrap();
    stored.set_matched_for_tests(Some(booked));
    assert_eq!(sure_on(&database, nov(24)), []);
}

#[test]
fn the_booking_of_one_order_settles_no_other() {
    let mut database = world();
    let club = payment("Verein", CLUB, 5_000);
    let first = send(&mut database, PaymentOrderKind::Transfer, &club, Some(nov(13)), at(nov(9), 6), ACCEPTED);
    send(&mut database, PaymentOrderKind::Transfer, &club, Some(nov(14)), at(nov(9), 7), ACCEPTED);
    let booked = entry(&mut database, "Verein", Some(CLUB), -5_000, nov(14));
    let stored = database.payment_orders.iter_mut().find(|stored| stored.id() == first).unwrap();
    stored.set_matched_for_tests(Some(booked));
    assert_eq!(sure(&database), [(nov(14), -5_000)]);
}

fn held(payment: &HeldPayment, schedule: &StandingOrderSchedule) -> HeldStandingOrder {
    HeldStandingOrder { backend_ref: String::new(), payment: payment.clone(), schedule: schedule.clone() }
}

/// The rent as a listed standing order, and `kind` sent an hour later.
fn after_the_list(kind: PaymentOrderKind, payment: &HeldPayment, state: PaymentOrderState) -> Database {
    let mut database = world();
    rent(&mut database);
    let order = listed(self::payment("Hausverwaltung", LANDLORD, 95_000), monthly(1));
    store(&mut database, GIRO, standing(vec![order]), at(TODAY, 6));
    send(&mut database, kind, payment, None, at(TODAY, 7), state);
    database
}

#[test]
fn a_new_standing_order_counts_before_a_list_shows_it() {
    let club = payment("Verein", CLUB, 5_000);
    let schedule = StandingOrderSchedule { first_execution: Some(dec(5)), ..monthly(5) };
    let kind = PaymentOrderKind::StandingOrder(schedule.clone());
    assert_eq!(sure(&after_the_list(kind.clone(), &club, ACCEPTED)), [(dec(1), -95_000), (dec(5), -5_000)]);
    let mut database = after_the_list(kind, &club, UNKNOWN);
    assert_eq!(
        coming_on(&database, TODAY),
        [(dec(1), -95_000, Certainty::Expected), (dec(5), -5_000, Certainty::OutcomeUnknown)]
    );
    // The next list has it, or hasn't.
    let rent = listed(payment("Hausverwaltung", LANDLORD, 95_000), monthly(1));
    store(&mut database, GIRO, standing(vec![rent.clone(), listed(club, schedule)]), at(TODAY, 8));
    assert_eq!(sure(&database), [(dec(1), -95_000), (dec(5), -5_000)]);
    store(&mut database, GIRO, standing(vec![rent.clone()]), at(TODAY, 9));
    assert_eq!(sure(&database), [(dec(1), -95_000)]);
    store_incomplete_over(&mut database, standing(vec![rent]), at(TODAY, 10));
    assert_eq!(coming_on(&database, TODAY).len(), 2, "not shown, but not all is");
}

/// Replaces the last list by one with an unreadable order.
fn store_incomplete_over(database: &mut Database, items: HeldItems, read: Timestamp) {
    let read = ReadHeldOrders { items, at: read, day: date_of(read), cut_short: false, left_out: 1 };
    assert_eq!(database.store_held_orders(GIRO, read), crate::HeldStored::Stored);
}

#[test]
fn a_changed_standing_order_pays_the_old_form_until_the_change() {
    let old = payment("Hausverwaltung", LANDLORD, 95_000);
    let change = |minor, effective| {
        let new = payment("Hausverwaltung", LANDLORD, minor);
        (PaymentOrderKind::StandingOrderChange { held: held(&old, &monthly(1)), schedule: monthly(1), effective }, new)
    };
    let (kind, new) = change(120_000, None);
    assert_eq!(sure(&after_the_list(kind, &new, ACCEPTED)), [(dec(1), -120_000)]);
    let (kind, new) = change(120_000, Some(dec(15)));
    let database = after_the_list(kind, &new, ACCEPTED);
    assert_eq!(sure(&database), [(dec(1), -95_000)]);
    let from_december: Vec<_> = sure_on(&database, dec(3)).into_iter().filter(|(day, _)| *day > dec(3)).collect();
    assert_eq!(from_december, [(date(2027, 1, 1), -120_000)]);

    // In doubt the dearer form counts, whichever it is.
    for (minor, expected) in [(120_000, -120_000), (80_000, -95_000)] {
        let (kind, new) = change(minor, None);
        let mut database = after_the_list(kind, &new, UNKNOWN);
        assert_eq!(in_doubt(&database), [(dec(1), expected)]);
        // Its entry may have either amount.
        for amount in [minor, 95_000] {
            let mut database = database.clone();
            entry(&mut database, "Hausverwaltung", Some(LANDLORD), -amount, dec(1));
            let open = coming_on(&database, dec(1));
            assert!(open.iter().all(|(day, ..)| *day > dec(1)), "{amount}: {open:?}");
        }
        store(&mut database, GIRO, standing(vec![listed(new, monthly(1))]), at(TODAY, 8));
        assert_eq!(sure(&database), [(dec(1), -minor)], "the next list decides");
    }
}

#[test]
fn a_standing_order_changed_with_kontofux_is_still_the_series_it_was() {
    // 950 € → 1,200 € → 1,500 €: far from what the recurring payment is.
    let schedule = StandingOrderSchedule { first_execution: Some(date(2026, 3, 1)), ..monthly(1) };
    let rent_of = |minor| payment("Hausverwaltung", LANDLORD, minor);
    let mut database = world();
    rent(&mut database);
    for (old, new, day) in [(95_000, 120_000, 5), (120_000, 150_000, 6)] {
        let kind = PaymentOrderKind::StandingOrderChange {
            held: held(&rent_of(old), &schedule),
            schedule: schedule.clone(),
            effective: None,
        };
        send(&mut database, kind, &rent_of(new), None, at(nov(day), 6), ACCEPTED);
    }
    assert_eq!(sure(&database), [(dec(1), -150_000)], "no list yet");
    store_incomplete(&mut database, standing(vec![listed(rent_of(150_000), schedule.clone())]), at(TODAY, 6));
    assert_eq!(sure(&database), [(dec(1), -150_000)], "nothing of the form in between");
    store(&mut database, GIRO, standing(vec![listed(rent_of(150_000), schedule)]), at(TODAY, 7));
    assert_eq!(sure(&database), [(dec(1), -150_000)], "nor is the rent of November late");
}

#[test]
fn a_deleted_standing_order_pays_until_the_deletion() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let delete = |effective| PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective };
    assert_eq!(sure(&after_the_list(delete(None), &rent, ACCEPTED)), [], "nor does its series");
    assert_eq!(sure(&after_the_list(delete(Some(dec(15))), &rent, ACCEPTED)), [(dec(1), -95_000)]);
    assert_eq!(in_doubt(&after_the_list(delete(None), &rent, UNKNOWN)), [(dec(1), -95_000)]);
}

#[test]
fn a_standing_order_suspended_since_the_list_leaves_out_what_was_ordered() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let suspend = PaymentOrderKind::StandingOrderSuspension {
        held: held(&rent, &monthly(1)),
        suspension: StandingOrderSuspension::Executions(1),
    };
    let database = after_the_list(suspend.clone(), &rent, ACCEPTED);
    assert_eq!(sure(&database), []);
    let january: Vec<_> = sure_on(&database, dec(3)).into_iter().filter(|(day, _)| *day > dec(3)).collect();
    assert_eq!(january, [(date(2027, 1, 1), -95_000)], "only the one");
    assert_eq!(in_doubt(&after_the_list(suspend, &rent, UNKNOWN)), [(dec(1), -95_000)]);
}

#[test]
fn an_order_about_a_standing_order_no_list_shows_still_counts() {
    // The list was never read: only the order names it.
    let club = payment("Verein", CLUB, 5_000);
    let mut database = world();
    let kind = PaymentOrderKind::StandingOrderDeletion { held: held(&club, &monthly(5)), effective: Some(dec(10)) };
    send(&mut database, kind, &club, None, at(TODAY, 5), ACCEPTED);
    let coming: Vec<_> = sure(&database).into_iter().filter(|(day, _)| *day > TODAY).collect();
    assert_eq!(coming, [(dec(5), -5_000)]);
}

#[test]
fn a_changed_or_deleted_transfer_is_laid_over_the_list() {
    let old = payment("Verein", CLUB, 5_000);
    let new = payment("Verein", CLUB, 7_000);
    let on_the_list = HeldTransfer { backend_ref: String::new(), payment: old.clone(), execution_date: dec(3) };
    let with = |kind: PaymentOrderKind, payment: &HeldPayment, day, state| {
        let mut database = world();
        store(&mut database, GIRO, transfers(vec![scheduled(old.clone(), dec(3))]), at(TODAY, 6));
        send(&mut database, kind, payment, Some(day), at(TODAY, 7), state);
        database
    };
    let change = PaymentOrderKind::ScheduledTransferChange { held: on_the_list.clone() };
    let mut changed = with(change.clone(), &new, dec(4), ACCEPTED);
    assert_eq!(sure(&changed), [(dec(4), -7_000)]);
    assert_eq!(in_doubt(&with(change.clone(), &new, dec(4), UNKNOWN)), [(dec(4), -7_000)]);
    let less = payment("Verein", CLUB, 1_000);
    assert_eq!(in_doubt(&with(change.clone(), &less, dec(4), UNKNOWN)), [(dec(3), -5_000)]);
    assert_eq!(in_doubt(&with(change, &new, date(2027, 1, 4), UNKNOWN)), [(dec(3), -5_000)], "beyond the outlook");
    store(&mut changed, GIRO, transfers(vec![scheduled(new, dec(4))]), at(TODAY, 8));
    assert_eq!(sure(&changed), [(dec(4), -7_000)], "once on the new list");

    let delete = PaymentOrderKind::ScheduledTransferDeletion { held: on_the_list };
    assert_eq!(sure(&with(delete.clone(), &old, dec(3), ACCEPTED)), []);
    assert_eq!(in_doubt(&with(delete, &old, dec(3), UNKNOWN)), [(dec(3), -5_000)]);
}

#[test]
fn a_transfer_sent_and_then_deleted_is_gone() {
    let club = payment("Verein", CLUB, 5_000);
    let mut database = world();
    send(&mut database, PaymentOrderKind::Transfer, &club, Some(dec(3)), at(nov(10), 6), ACCEPTED);
    let on_the_list = HeldTransfer { backend_ref: String::new(), payment: club.clone(), execution_date: dec(3) };
    let delete = PaymentOrderKind::ScheduledTransferDeletion { held: on_the_list };
    send(&mut database, delete, &club, Some(dec(3)), at(nov(11), 6), ACCEPTED);
    assert_eq!(sure(&database), []);
    store(&mut database, GIRO, transfers(vec![]), at(TODAY, 6));
    assert_eq!(sure(&database), [], "also when a list was read since");
}

// Orders carried out at once.

#[test]
fn an_immediate_order_counts_until_the_balance_shows_it() {
    let club = payment("Verein", CLUB, 5_000);
    let with = |kind: PaymentOrderKind, sent: Timestamp, read: Timestamp, state| {
        let mut database = world();
        send(&mut database, kind, &club, None, sent, state);
        synced(&mut database, GIRO, read);
        coming_on(&database, TODAY)
    };
    let counted = |certainty| vec![(TODAY, -5_000, certainty)];
    let (transfer, instant) = (PaymentOrderKind::Transfer, PaymentOrderKind::InstantTransfer);
    for kind in [transfer.clone(), instant.clone(), PaymentOrderKind::InternalTransfer] {
        assert_eq!(with(kind.clone(), at(TODAY, 7), at(TODAY, 6), ACCEPTED), counted(Certainty::Expected), "{kind:?}");
        assert_eq!(with(kind, at(TODAY, 7), at(TODAY, 6), UNKNOWN), counted(Certainty::OutcomeUnknown));
    }
    assert_eq!(with(instant, at(TODAY, 7), at(TODAY, 8), ACCEPTED), []);
    assert_eq!(with(transfer.clone(), at(TODAY, 7), at(TODAY, 8), ACCEPTED).len(), 1, "booked the next banking day");
    // Sent on Friday, read on Sunday and on Monday.
    assert_eq!(with(transfer.clone(), at(nov(13), 7), at(nov(15), 8), ACCEPTED).len(), 1);
    assert_eq!(with(transfer, at(nov(13), 7), at(nov(16), 8), ACCEPTED), []);
}

#[test]
fn an_immediate_order_is_its_entry_and_one_payment_of_a_series() {
    let mut database = world();
    rent(&mut database);
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let today = dec(1);
    synced(&mut database, GIRO, at(today, 6));
    send(&mut database, PaymentOrderKind::Transfer, &rent, None, at(today, 7), ACCEPTED);
    let after = |database: &Database| sure_on(database, today).into_iter().filter(|(day, _)| *day <= today).count();
    assert_eq!(after(&database), 1, "the rent sent by hand is the December rent");
    entry(&mut database, "Hausverwaltung", Some(LANDLORD), -95_000, today);
    assert_eq!(after(&database), 0);
}

#[test]
fn a_failed_instant_transfer_does_not_count() {
    let club = payment("Verein", CLUB, 5_000);
    let with = |status| {
        let mut database = world();
        let outcome = (ACCEPTED, Some(status));
        send_from(&mut database, GIRO, PaymentOrderKind::InstantTransfer, &club, None, at(TODAY, 7), outcome);
        sure(&database).len()
    };
    assert_eq!(with(InstantStatus::InProcess), 1);
    assert_eq!(with(InstantStatus::Executed), 1, "the balance was read before");
    assert_eq!(with(InstantStatus::Failed), 0);
}

#[test]
fn without_a_link_an_immediate_order_is_waited_for_fifteen_days() {
    let club = payment("Verein", CLUB, 5_000);
    let mut database = world();
    send(&mut database, PaymentOrderKind::Transfer, &club, None, at(nov(1), 7), ACCEPTED);
    database.account_links.clear();
    assert_eq!(sure(&database), [(nov(1), -5_000)]);
    assert_eq!(sure_on(&database, nov(17)), []);
}

#[test]
fn every_payment_of_a_collective_order_counts() {
    let mut database = world();
    let payments = [("Verein", CLUB, 5_000), ("Haus", LANDLORD, 7_000)]
        .map(|(name, iban, minor)| CollectivePayment {
            payment: payment(name, iban, minor),
            payee_verification: None,
            matched_transaction_id: None,
            extras: BankExtras::default(),
        })
        .to_vec();
    let kind = PaymentOrderKind::CollectiveTransfer { instant: false, single_bookings: true, payments };
    send(&mut database, kind, &payment("Verein", CLUB, 12_000), None, at(TODAY, 7), ACCEPTED);
    let mut coming = sure(&database);
    coming.sort_unstable();
    assert_eq!(coming, [(TODAY, -7_000), (TODAY, -5_000)]);
    entry(&mut database, "Haus", Some(LANDLORD), -7_000, TODAY);
    assert_eq!(sure(&database), [(TODAY, -5_000)]);
}

// An account kept twice.

/// The current account twice: the copy read today, the original last week,
/// both with the rent and the standing order.
fn twice() -> (Database, u64) {
    let mut database = world();
    rent(&mut database);
    let copy = database.add_account("Other", "Giro again".to_string(), AccountType::Checking, eur(200_000));
    let mut rows: Vec<Transaction> = database.transactions.iter().cloned().collect();
    rows.iter_mut().for_each(|row| row.account_id = copy);
    for row in rows {
        add(&mut database, row);
    }
    link(&mut database, copy, GIRO_IBAN, at(TODAY, 7));
    database.set_same_as(copy, Some(GIRO)).unwrap();
    synced(&mut database, GIRO, at(nov(9), 6));
    (database, copy)
}

fn all(database: &Database, today: Date) -> Vec<(Date, i64)> {
    let outlook = outlook(database, today, ReportScope::All);
    outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor())).collect()
}

#[test]
fn an_account_kept_twice_counts_once() {
    let (mut database, copy) = twice();
    assert_eq!(outlook(&database, TODAY, ReportScope::All).days[0].expected, eur(200_000));
    assert_eq!(all(&database, TODAY), [(dec(1), -95_000)], "one series");

    let order = || standing(vec![listed(payment("Hausverwaltung", LANDLORD, 95_000), monthly(1))]);
    store(&mut database, GIRO, order(), at(nov(9), 6));
    assert_eq!(all(&database, TODAY), [(dec(1), -95_000)], "the list of the other copy");
    store(&mut database, copy, order(), at(TODAY, 7));
    assert_eq!(all(&database, TODAY), [(dec(1), -95_000)]);
    assert_eq!(outlook(&database, TODAY, ReportScope::All).lists.len(), 1);
}

#[test]
fn an_order_sent_from_either_copy_counts_once() {
    let (mut database, copy) = twice();
    let club = payment("Verein", CLUB, 5_000);
    let day = Some(dec(3));
    send_from(&mut database, GIRO, PaymentOrderKind::Transfer, &club, day, at(TODAY, 8), (ACCEPTED, None));
    assert_eq!(all(&database, TODAY), [(dec(1), -95_000), (dec(3), -5_000)]);
    send_from(&mut database, copy, PaymentOrderKind::Transfer, &club, day, at(TODAY, 9), (ACCEPTED, None));
    assert_eq!(all(&database, TODAY).len(), 3, "two orders are two");
}

#[test]
fn what_one_copy_paid_is_not_due_on_the_other() {
    let (mut database, copy) = twice();
    let today = dec(2);
    // The original has the older entries only, the copy too few of its own
    // for a recurring payment.
    let october = date(2026, 10, 15);
    database.transactions.retain(|tx| tx.account_id == GIRO || tx.booking_date > october);
    let late = |database: &Database| all(database, today).into_iter().filter(|(day, _)| *day <= today).count();
    assert_eq!(late(&database), 1, "the December rent is late");
    add(&mut database, Transaction { account_id: copy, ..tx("Hausverwaltung", Some(LANDLORD), -95_000, dec(1)) });
    assert_eq!(late(&database), 0, "the copy that counts has it");
}

#[test]
fn a_payment_both_copies_have_is_one_of_its_series() {
    let (database, copy) = twice();
    let analysis = Analysis::build(&database, TODAY);
    let series = analysis.recurring(ReportScope::All).unwrap();
    let rents: Vec<_> = series.series.iter().filter(|series| series.name == "Hausverwaltung").collect();
    assert_eq!(rents.len(), 1);
    assert_eq!(rents[0].transactions.len(), 9);
    // Of either copy it is recurring, not everyday spending.
    let of_series = |account: u64| {
        let rents = analysis.rows.iter().filter(|row| analysis.accounts[row.account as usize] == account);
        rents.filter(|row| row.amount == -95_000 && row.series != crate::reports::analysis::NONE).count()
    };
    assert_eq!((of_series(GIRO), of_series(copy)), (9, 9));
}

#[test]
fn two_equal_payments_on_a_day_stay_two_on_an_account_kept_twice() {
    let (mut database, copy) = twice();
    for (account, count) in [(GIRO, 1), (copy, 2)] {
        for _ in 0..count {
            add(&mut database, Transaction { account_id: account, ..tx("Verein", Some(CLUB), -700, nov(3)) });
        }
    }
    let occurrences = database.transactions.iter().filter(|tx| tx.amount == eur(-700)).map(|tx| {
        let account = u32::from(tx.account_id == copy);
        crate::reports::recurring::Occurrence::new(tx, account, Counterpart::None, None).unwrap()
    });
    let (single, copies) = crate::reports::recurring::without_copies(occurrences.collect(), &[0, 0]);
    assert_eq!((single.len(), copies.len()), (2, 1));
}
