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
use crate::reports::{
    Analysis, ManualRecurring, Outlook, PeriodMode, RecurringDecision, RecurringSeries, ReportScope, SeriesKey,
};
use crate::{
    AccountType, Availability, BackendId, BankAccount, BankExtras, BookingStatus, CollectivePayment, ConnectionKind,
    FinTsPinTan, HeldAttempt, HeldItems, HeldOutcome, HeldStandingOrder, HeldTransfer, LinkDecision, ListedSuspension,
    PaymentDraft, PaymentOutcome, PaymentRules, ReadHeldOrders,
};

pub(in crate::reports) const GIRO: u64 = 1;
pub(in crate::reports) const SAVINGS: u64 = 2;
pub(in crate::reports) const SAVINGS_IBAN: &str = "DE02120300000000202051";
const GIRO_IBAN: &str = "DE02500105170137075030";
pub(in crate::reports) const LANDLORD: &str = "AT611904300234573201";
pub(in crate::reports) const CLUB: &str = "NL91ABNA0417164300";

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
    let stored = database.store_held_orders(account, a_list(database, account, items, read));
    assert_eq!(stored, crate::HeldStored::Stored);
}

/// `items` as the account's bank gave them, all of them.
pub(super) fn a_list(database: &Database, account: u64, items: HeldItems, read: Timestamp) -> ReadHeldOrders {
    let connection_id = database.account_link(account).unwrap().connection_id;
    ReadHeldOrders { connection_id, items, at: read, day: date_of(read), cut_short: false, left_out: 0 }
}

/// One the bank says isn't all.
fn store_incomplete(database: &mut Database, items: HeldItems, read: Timestamp) {
    let read = ReadHeldOrders { cut_short: true, ..a_list(database, GIRO, items, read) };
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

/// As [`sure_on`], when the bank was asked that morning.
fn sure_read_on(database: &Database, today: Date) -> Vec<(Date, i64)> {
    let mut database = database.clone();
    synced(&mut database, GIRO, at(today, 6));
    sure_on(&database, today)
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
    let days =
        |database: &Database| -> Vec<Date> { sure_read_on(database, friday).iter().map(|(day, _)| *day).collect() };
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
fn an_internal_transfer_takes_nothing_from_the_accounts_together() {
    let iban = "FR1420041010050500013M02606";
    let sent = |to: &str| {
        let mut database = world();
        let second = database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(10_000));
        database.account_mut(second).unwrap().iban = Some(iban.to_string());
        let kind = PaymentOrderKind::InternalTransfer;
        send(&mut database, kind, &payment("Ich", to, 20_000), None, at(TODAY, 7), ACCEPTED);
        database
    };
    let coming = |database: &Database, scope| {
        let outlook = outlook(database, TODAY, scope);
        let amounts: Vec<i64> = outlook.payments.iter().map(|payment| payment.amount.minor()).collect();
        (amounts, outlook.periods[1].expected_end)
    };
    let giro = ReportScope::Account(GIRO);
    let database = sent(iban);
    assert_eq!(coming(&database, giro), (vec![-20_000], eur(180_000)));
    assert_eq!(coming(&database, ReportScope::All), (vec![], eur(210_000)), "it stays among them");
    // The forecast doesn't count savings, so what goes there is gone.
    assert_eq!(coming(&sent(SAVINGS_IBAN), ReportScope::All), (vec![-20_000], eur(190_000)));
    // Booked, or read since: the balance has it.
    let mut booked = database.clone();
    entry(&mut booked, "Ich", Some(iban), -20_000, TODAY);
    assert_eq!(coming(&booked, giro).0, []);
    let mut read = database;
    synced(&mut read, GIRO, at(TODAY, 8));
    assert_eq!(coming(&read, giro).0, []);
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

#[test]
fn what_is_missing_is_waited_for_until_the_bank_was_asked() {
    let mut database = world();
    store(&mut database, GIRO, standing(vec![listed(payment("Haus", LANDLORD, 95_000), monthly(1))]), at(nov(1), 6));
    store(&mut database, GIRO, transfers(vec![scheduled(payment("Verein", CLUB, 5_000), nov(2))]), at(nov(1), 6));
    let missing = |read: Date, today: Date| -> Vec<(Date, i64)> {
        let mut database = database.clone();
        synced(&mut database, GIRO, at(read, 6));
        sure_on(&database, today).into_iter().filter(|(day, _)| *day <= today).collect()
    };
    let both = [(nov(1), -95_000), (nov(2), -5_000)];
    assert_eq!(missing(nov(1), nov(20)), both, "the balance is from before them");
    assert_eq!(missing(nov(16), nov(20)), both);
    assert_eq!(missing(nov(17), nov(20)), both[1..], "15 days on it isn't on the account");
    assert_eq!(missing(nov(18), nov(20)), []);
    // Of a balance that old nobody can say what is missing.
    assert_eq!(
        missing(nov(1), date(2027, 1, 2)),
        [(nov(1), -95_000), (nov(2), -5_000), (dec(1), -95_000), (date(2027, 1, 1), -95_000)]
    );
    assert!(!missing(nov(1), date(2027, 1, 3)).contains(&both[0]));
}

// Standing orders changed at the bank: it doesn't say what they paid before.

/// What is to come with the rent of 950 € on the 1st and `orders` on the
/// bank's list.
fn at_the_bank(orders: Vec<ListedStandingOrder>, prepare: impl Fn(&mut Database)) -> Vec<(Date, i64)> {
    let mut database = world();
    rent(&mut database);
    prepare(&mut database);
    store(&mut database, GIRO, standing(orders), at(TODAY, 6));
    let mut coming = sure(&database);
    coming.sort_unstable();
    coming
}

#[test]
fn a_standing_order_changed_at_the_bank_is_still_the_series_it_was() {
    let rent = |minor| payment("Hausverwaltung", LANDLORD, minor);
    let nothing = |_: &mut Database| {};
    for minor in [120_000, 50_000] {
        let coming = at_the_bank(vec![listed(rent(minor), monthly(1))], nothing);
        assert_eq!(coming, [(dec(1), -minor)], "nor is that of November late");
    }
    let from_december = StandingOrderSchedule { first_execution: Some(dec(1)), ..monthly(1) };
    assert_eq!(at_the_bank(vec![listed(rent(120_000), from_december)], nothing), [(dec(1), -120_000)]);
    // The first new payment isn't one of the series yet.
    let mut database = world();
    self::rent(&mut database);
    store(&mut database, GIRO, standing(vec![listed(rent(120_000), monthly(1))]), at(TODAY, 6));
    entry(&mut database, "Hausverwaltung", Some(LANDLORD), -120_000, dec(1));
    assert_eq!(sure_read_on(&database, dec(2)), [(date(2027, 1, 1), -120_000)]);
}

#[test]
fn an_order_beside_a_series_of_quite_another_amount_hides_no_payment() {
    let order = |minor, day| listed(payment("Hausverwaltung", LANDLORD, minor), monthly(day));
    let nothing = |_: &mut Database| {};
    let count = |coming: Vec<(Date, i64)>, minor: i64| {
        coming.iter().filter(|(day, amount)| *day > TODAY && *amount == -minor).count()
    };
    // Two orders to the payee: either may be the rent.
    let coming = at_the_bank(vec![order(120_000, 1), order(5_000, 1)], nothing);
    assert_eq!([120_000, 5_000, 95_000].map(|minor| count(coming.clone(), minor)), [1, 1, 1]);
    // Two recurring payments to it.
    let garage = |database: &mut Database| {
        for month in 3..=11 {
            entry(database, "Hausverwaltung", Some(LANDLORD), -30_000, date(2026, month, 5));
        }
    };
    let coming = at_the_bank(vec![order(120_000, 1)], garage);
    assert_eq!([120_000, 30_000, 95_000].map(|minor| count(coming.clone(), minor)), [1, 1, 1]);
    // On quite another day, or every other month.
    assert_eq!(count(at_the_bank(vec![order(120_000, 15)], nothing), 95_000), 1);
    let mut rarely = order(120_000, 1);
    rarely.schedule.cycle = 2;
    assert_eq!(count(at_the_bank(vec![rarely], nothing), 95_000), 1);
    // It paid its own amount while the series went on: on its day, or before.
    for day in [nov(1), nov(2), date(2026, 10, 1)] {
        let paid = |database: &mut Database| {
            entry(database, "Hausverwaltung", Some(LANDLORD), -5_000, day);
        };
        assert_eq!(count(at_the_bank(vec![order(5_000, 1)], paid), 95_000), 1, "{day:?}");
    }
    // The list isn't complete: there may be another order.
    let mut cut_short = world();
    rent(&mut cut_short);
    store_incomplete(&mut cut_short, standing(vec![order(5_000, 1)]), at(TODAY, 6));
    let coming = sure(&cut_short);
    assert_eq!([5_000, 95_000].map(|minor| count(coming.clone(), minor)), [1, 1]);
    // Set up with Kontofux: it is new.
    let set_up = |database: &mut Database| {
        let kind = PaymentOrderKind::StandingOrder(monthly(1));
        send(database, kind, &payment("Hausverwaltung", LANDLORD, 5_000), None, at(nov(5), 6), ACCEPTED);
    };
    let coming = at_the_bank(vec![order(5_000, 1)], set_up);
    assert_eq!([5_000, 95_000].map(|minor| count(coming.clone(), minor)), [1, 1]);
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
    assert_eq!(sure_read_on(&database, dec(5)), [(nov(20), -5_000)]);
    assert_eq!(sure_read_on(&database, dec(6)), []);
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

#[test]
fn a_list_of_the_day_a_standing_order_was_sent_need_not_show_it_yet() {
    let club = payment("Verein", CLUB, 5_000);
    let schedule = StandingOrderSchedule { first_execution: Some(dec(5)), ..monthly(5) };
    let sent = after_the_list(PaymentOrderKind::StandingOrder(schedule.clone()), &club, ACCEPTED);
    let rent = || listed(payment("Hausverwaltung", LANDLORD, 95_000), monthly(1));
    let both = [(dec(1), -95_000), (dec(5), -5_000)];
    let without = then_listed(&sent, vec![rent()], TODAY);
    assert_eq!(sure(&without), both);
    assert_eq!(sure(&then_listed(&sent, vec![rent(), listed(club.clone(), schedule.clone())], TODAY)), both, "once");
    let next_day = then_listed(&without, vec![rent()], nov(17));
    assert_eq!(sure_on(&next_day, nov(17)), [(dec(1), -95_000)], "that list decides");
    // Taken back the same day, it is gone.
    let mut deleted = without;
    let delete = PaymentOrderKind::StandingOrderDeletion { held: held(&club, &schedule), effective: None };
    send(&mut deleted, delete, &club, None, at(TODAY, 9), ACCEPTED);
    assert_eq!(sure(&deleted), [(dec(1), -95_000)]);
    assert_eq!(sure(&then_listed(&deleted, vec![rent()], nov(17))), [(dec(1), -95_000)]);
}

/// Replaces the last list by one with an unreadable order.
fn store_incomplete_over(database: &mut Database, items: HeldItems, read: Timestamp) {
    let read = ReadHeldOrders { left_out: 1, ..a_list(database, GIRO, items, read) };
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

/// Reads a list with `orders` on `day`.
fn then_listed(database: &Database, orders: Vec<ListedStandingOrder>, day: Date) -> Database {
    let mut database = database.clone();
    store(&mut database, GIRO, standing(orders), at(day, 8));
    synced(&mut database, GIRO, at(day, 8));
    database
}

/// What is paid from `today` on, without what is late.
fn from(database: &Database, today: Date) -> Vec<(Date, i64)> {
    sure_on(database, today).into_iter().filter(|(day, _)| *day > today).collect()
}

const NEW_YEAR: Date = Date::new(2027, 1, 1).unwrap();

#[test]
fn a_list_does_not_decide_about_a_change_still_to_come() {
    let old = payment("Hausverwaltung", LANDLORD, 95_000);
    let new = payment("Hausverwaltung", LANDLORD, 120_000);
    let change = |payment: &HeldPayment, effective, state| {
        let kind =
            PaymentOrderKind::StandingOrderChange { held: held(&old, &monthly(1)), schedule: monthly(1), effective };
        after_the_list(kind, payment, state)
    };
    let changed = change(&new, Some(dec(15)), ACCEPTED);
    let old_form = || vec![listed(old.clone(), monthly(1))];
    let still_old = then_listed(&changed, old_form(), nov(17));
    assert_eq!(from(&still_old, nov(17)), [(dec(1), -95_000)]);
    assert_eq!(from(&still_old, dec(3)), [(NEW_YEAR, -120_000)]);
    // The bank may show the new form at once.
    let new_form = then_listed(&changed, vec![listed(new.clone(), monthly(1))], nov(17));
    assert_eq!(from(&new_form, nov(17)), [(dec(1), -95_000)], "but pays the old one until then");
    assert_eq!(from(&new_form, dec(3)), [(NEW_YEAR, -120_000)]);
    // Once the day has come, the list decides.
    assert_eq!(from(&then_listed(&changed, old_form(), dec(14)), dec(16)), [(NEW_YEAR, -120_000)]);
    assert_eq!(from(&then_listed(&changed, old_form(), dec(15)), dec(16)), [(NEW_YEAR, -95_000)]);
    assert_eq!(from(&then_listed(&change(&new, None, ACCEPTED), old_form(), nov(17)), dec(3)), [(NEW_YEAR, -95_000)]);
    // In doubt the dearer form still counts.
    let in_doubt = then_listed(&change(&new, Some(dec(15)), UNKNOWN), old_form(), nov(17));
    let january: Vec<_> = coming_on(&in_doubt, dec(3)).into_iter().filter(|(day, ..)| *day > dec(3)).collect();
    assert_eq!(january, [(NEW_YEAR, -120_000, Certainty::OutcomeUnknown)]);
}

#[test]
fn a_standing_order_that_changes_later_is_still_named_as_the_bank_lists_it() {
    let rent = |minor| payment("Hausverwaltung", LANDLORD, minor);
    let on_the_list = || held(&rent(95_000), &monthly(1));
    let change =
        PaymentOrderKind::StandingOrderChange { held: on_the_list(), schedule: monthly(1), effective: Some(dec(15)) };
    let changed = after_the_list(change.clone(), &rent(120_000), ACCEPTED);
    let mut again = changed.clone();
    send(&mut again, change, &rent(130_000), None, at(TODAY, 8), ACCEPTED);
    assert_eq!(from(&again, TODAY), [(dec(1), -95_000)]);
    assert_eq!(from(&again, dec(3)), [(NEW_YEAR, -130_000)], "one of the two changes");
    let mut deleted = changed;
    let delete = PaymentOrderKind::StandingOrderDeletion { held: on_the_list(), effective: Some(dec(20)) };
    send(&mut deleted, delete, &rent(95_000), None, at(TODAY, 8), ACCEPTED);
    assert_eq!(from(&deleted, dec(3)), []);
}

#[test]
fn a_list_does_not_decide_about_a_deletion_still_to_come() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let delete = |effective| {
        let kind = PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective };
        after_the_list(kind, &rent, ACCEPTED)
    };
    let still = || vec![listed(rent.clone(), monthly(1))];
    let later = then_listed(&delete(Some(dec(15))), still(), nov(17));
    assert_eq!(from(&later, nov(17)), [(dec(1), -95_000)]);
    assert_eq!(from(&later, dec(3)), []);
    let at_once = then_listed(&delete(None), still(), nov(17));
    assert_eq!(from(&at_once, nov(17)), [(dec(1), -95_000)], "the bank still has it");
}

#[test]
fn a_deleted_standing_order_stays_gone_when_the_list_lacks_it() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let delete = |effective, state| {
        let kind = PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective };
        after_the_list(kind, &rent, state)
    };
    for effective in [None, Some(dec(15))] {
        let deleted = then_listed(&delete(effective, ACCEPTED), vec![], nov(17));
        let until_then = if effective.is_some() { vec![(dec(1), -95_000)] } else { vec![] };
        assert_eq!(from(&deleted, nov(17)), until_then, "{effective:?}");
        assert_eq!(from(&deleted, dec(3)), [], "{effective:?}: nor does its series come back");
        // Paid by hand since: the recurring payment goes on.
        let mut by_hand = deleted.clone();
        entry(&mut by_hand, "Hausverwaltung", Some(LANDLORD), -95_000, dec(1));
        entry(&mut by_hand, "Hausverwaltung", Some(LANDLORD), -95_000, NEW_YEAR);
        assert_eq!(sure_read_on(&by_hand, date(2027, 1, 2)), [(date(2027, 2, 1), -95_000)]);
    }
    // Its last payment may not be booked yet.
    let mut on_the_day = world();
    self::rent(&mut on_the_day);
    let kind = PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective: None };
    send(&mut on_the_day, kind, &rent, None, at(dec(1), 7), ACCEPTED);
    let on_the_day = then_listed(&on_the_day, vec![], dec(1));
    assert_eq!(sure_on(&on_the_day, dec(2)), [(dec(1), -95_000)]);
    // In doubt the careful side counts: its series does.
    assert_eq!(from(&then_listed(&delete(None, UNKNOWN), vec![], nov(17)), nov(17)), [(dec(1), -95_000)]);
}

#[test]
fn a_deleted_standing_order_hides_no_payment_it_did_not_make() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let delete = || PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective: None };
    let shown = || vec![listed(rent.clone(), monthly(1))];
    let coming = |database: &Database, today| sure_read_on(database, today);
    // Set up for December and taken back before it ever ran: the rent is
    // paid by hand.
    let schedule = StandingOrderSchedule { first_execution: Some(dec(1)), ..monthly(1) };
    let mut set_up = world();
    self::rent(&mut set_up);
    send(&mut set_up, PaymentOrderKind::StandingOrder(schedule), &rent, None, at(nov(10), 6), ACCEPTED);
    let on_a_list = then_listed(&set_up, shown(), nov(12));
    for mut never_ran in [set_up.clone(), on_a_list] {
        assert_eq!(coming(&never_ran, nov(13)), [(dec(1), -95_000)], "nor is November's late");
        let mut elsewhere = never_ran.clone();
        send(&mut never_ran, delete(), &rent, None, at(nov(14), 6), ACCEPTED);
        assert_eq!(coming(&never_ran, TODAY), [(dec(1), -95_000)]);
        assert_eq!(coming(&then_listed(&never_ran, vec![], TODAY), TODAY), [(dec(1), -95_000)]);
        // Nor does one changed to another payee before.
        let change = PaymentOrderKind::StandingOrderChange {
            held: held(&rent, &monthly(1)),
            schedule: monthly(1),
            effective: None,
        };
        let club = payment("Verein", CLUB, 5_000);
        send(&mut elsewhere, change, &club, None, at(nov(14), 6), ACCEPTED);
        let mut both = coming(&elsewhere, TODAY);
        both.sort_unstable();
        assert_eq!(both, [(dec(1), -95_000), (dec(1), -5_000)]);
    }
    // It ran until November, and the rent is paid by hand right after.
    let mut by_hand = world();
    self::rent(&mut by_hand);
    by_hand = then_listed(&by_hand, shown(), nov(27));
    send(&mut by_hand, delete(), &rent, None, at(nov(28), 6), ACCEPTED);
    by_hand = then_listed(&by_hand, vec![], nov(29));
    assert_eq!(coming(&by_hand, nov(30)), []);
    entry(&mut by_hand, "Hausverwaltung", Some(LANDLORD), -95_000, dec(1));
    assert_eq!(coming(&by_hand, dec(2)), [(NEW_YEAR, -95_000)]);
}

#[test]
fn an_order_set_up_again_owes_nothing_from_before() {
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let mut database = world();
    entry(&mut database, "Hausverwaltung", Some(LANDLORD), -95_000, nov(1));
    let delete = PaymentOrderKind::StandingOrderDeletion { held: held(&rent, &monthly(1)), effective: None };
    send(&mut database, delete, &rent, None, at(nov(5), 6), ACCEPTED);
    let schedule = StandingOrderSchedule { first_execution: Some(dec(1)), ..monthly(1) };
    send(&mut database, PaymentOrderKind::StandingOrder(schedule), &rent, None, at(nov(5), 7), ACCEPTED);
    let listed_again = then_listed(&database, vec![listed(rent.clone(), monthly(1))], nov(6));
    for database in [database, listed_again] {
        assert_eq!(sure_read_on(&database, nov(7)), [(dec(1), -95_000)]);
    }
}

#[test]
fn an_order_that_begins_later_leaves_its_series_until_then() {
    // The bank doesn't say when it begins; the order did.
    let rent = payment("Hausverwaltung", LANDLORD, 95_000);
    let schedule = StandingOrderSchedule { first_execution: Some(NEW_YEAR), ..monthly(1) };
    let mut database = world();
    self::rent(&mut database);
    send(&mut database, PaymentOrderKind::StandingOrder(schedule), &rent, None, at(nov(10), 6), ACCEPTED);
    let database = then_listed(&database, vec![listed(rent.clone(), monthly(1))], TODAY);
    assert_eq!(sure(&database), [(dec(1), -95_000)]);
    assert_eq!(from(&database, dec(3)), [(NEW_YEAR, -95_000)]);
}

#[test]
fn a_standing_order_changed_to_another_payee_pays_only_that_one() {
    let schedule = StandingOrderSchedule { first_execution: Some(date(2026, 3, 1)), ..monthly(1) };
    let (old, new) = (payment("Hausverwaltung", LANDLORD, 95_000), payment("Neue Verwaltung", CLUB, 95_000));
    let third = payment("Dritte Verwaltung", SAVINGS_IBAN, 95_000);
    let change = |held_payment: &HeldPayment| PaymentOrderKind::StandingOrderChange {
        held: held(held_payment, &schedule),
        schedule: schedule.clone(),
        effective: None,
    };
    let mut changed = world();
    rent(&mut changed);
    send(&mut changed, change(&old), &new, None, at(nov(5), 6), ACCEPTED);
    let order = |payment: &HeldPayment| vec![listed(payment.clone(), schedule.clone())];
    let all = |database: &Database| sure_read_on(database, nov(17));
    assert_eq!(all(&changed), [(dec(1), -95_000)]);
    assert_eq!(all(&then_listed(&changed, order(&new), nov(17))), [(dec(1), -95_000)], "nor is November late");
    send(&mut changed, change(&new), &third, None, at(nov(6), 6), ACCEPTED);
    assert_eq!(all(&changed), [(dec(1), -95_000)]);
    assert_eq!(all(&then_listed(&changed, order(&third), nov(17))), [(dec(1), -95_000)], "changed twice");
    // The bank writes it another way than it was ordered.
    let mut other_day = order(&third);
    other_day[0].schedule.execution_day = 2;
    other_day[0].schedule.first_execution = Some(dec(2));
    assert_eq!(all(&then_listed(&changed, other_day, nov(17))), [(dec(2), -95_000)]);
    // Only the amount was changed, and the bank has no such order: whether
    // the rent goes on nobody knows, so it counts.
    let mut dearer = world();
    rent(&mut dearer);
    send(&mut dearer, change(&old), &payment("Hausverwaltung", LANDLORD, 99_000), None, at(nov(5), 6), ACCEPTED);
    assert_eq!(all(&then_listed(&dearer, vec![], nov(17))), [(dec(1), -95_000)]);
}

#[test]
fn two_equal_orders_changed_alike_stay_two() {
    let rent = |minor| payment("Hausverwaltung", LANDLORD, minor);
    let mut database = world();
    for month in 3..=11 {
        for _ in 0..2 {
            entry(&mut database, "Hausverwaltung", Some(LANDLORD), -95_000, date(2026, month, 1));
        }
    }
    let change = PaymentOrderKind::StandingOrderChange {
        held: held(&rent(95_000), &monthly(1)),
        schedule: monthly(1),
        effective: None,
    };
    let two = |minor| vec![listed(rent(minor), monthly(1)), listed(rent(minor), monthly(1))];
    store(&mut database, GIRO, standing(two(95_000)), at(nov(4), 6));
    for hour in [6, 7] {
        send(&mut database, change.clone(), &rent(120_000), None, at(nov(5), hour), ACCEPTED);
        let expected = if hour == 6 { [-120_000, -95_000] } else { [-120_000; 2] };
        let mut coming = from(&database, TODAY);
        coming.sort_unstable();
        assert_eq!(coming, expected.map(|minor| (dec(1), minor)));
    }
    let read = then_listed(&database, two(120_000), TODAY);
    assert_eq!(sure(&read), [(dec(1), -120_000); 2], "each paid 950 € in November");
}

#[test]
fn past_payments_of_a_changed_order_are_no_everyday_spending() {
    let mut database = world();
    rent(&mut database);
    let kind = PaymentOrderKind::StandingOrderChange {
        held: held(&payment("Hausverwaltung", LANDLORD, 95_000), &monthly(1)),
        schedule: monthly(1),
        effective: None,
    };
    send(&mut database, kind, &payment("Hausverwaltung", LANDLORD, 150_000), None, at(nov(5), 6), ACCEPTED);
    let new = || standing(vec![listed(payment("Hausverwaltung", LANDLORD, 150_000), monthly(1))]);
    store(&mut database, GIRO, new(), at(TODAY, 6));
    assert_eq!(Analysis::build(&database, TODAY).planned.regular.len(), 9);
    // Changed at the bank.
    database.payment_orders = Default::default();
    assert_eq!(Analysis::build(&database, TODAY).planned.regular.len(), 9);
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
fn an_account_does_not_expect_what_a_standing_order_no_longer_sends_it() {
    const HOUSEHOLD_IBAN: &str = "DE75512108001245126199";
    let mut database = world();
    let household = database.add_account("Bank", "Household".to_string(), AccountType::Checking, eur(0));
    database.account_mut(household).unwrap().iban = Some(HOUSEHOLD_IBAN.to_string());
    database.account_mut(GIRO).unwrap().iban = Some(GIRO_IBAN.to_string());
    for month in 3..=11 {
        entry(&mut database, "Household", Some(HOUSEHOLD_IBAN), -50_000, date(2026, month, 1));
        let received = tx("Giro", Some(GIRO_IBAN), 50_000, date(2026, month, 1));
        add(&mut database, Transaction { account_id: household, ..received });
    }
    let order = |minor| listed(payment("Household", HOUSEHOLD_IBAN, minor), monthly(1));
    let expected = |database: &Database| -> Vec<(Date, i64)> {
        let outlook = outlook(database, TODAY, ReportScope::Account(household));
        outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor())).collect()
    };
    let with = |order: ListedStandingOrder| {
        let mut database = database.clone();
        store(&mut database, GIRO, standing(vec![order]), at(TODAY, 6));
        database
    };
    let paid = vec![(dec(1), 50_000)];
    assert_eq!(expected(&database), paid);
    assert_eq!(expected(&with(order(50_000))), paid);
    assert_eq!(expected(&with(order(20_000))), [], "changed at the bank: less comes, but not what came before");
    let mut suspended = order(50_000);
    suspended.suspension = Some(ListedSuspension {
        from: None,
        end: Some(StandingOrderSuspension::Until(dec(20))),
        yearly: false,
        amount: None,
    });
    assert_eq!(expected(&with(suspended)), []);
    let sent = |kind: PaymentOrderKind, minor, state| {
        let mut database = with(order(50_000));
        send(&mut database, kind, &payment("Household", HOUSEHOLD_IBAN, minor), None, at(TODAY, 7), state);
        expected(&database)
    };
    let on_the_list = || held(&payment("Household", HOUSEHOLD_IBAN, 50_000), &monthly(1));
    let delete = |effective| PaymentOrderKind::StandingOrderDeletion { held: on_the_list(), effective };
    assert_eq!(sent(delete(None), 50_000, ACCEPTED), []);
    assert_eq!(sent(delete(Some(dec(15))), 50_000, ACCEPTED), paid);
    assert_eq!(sent(delete(None), 50_000, UNKNOWN), [], "the careful side of money in is that it doesn't come");
    let change = PaymentOrderKind::StandingOrderChange { held: on_the_list(), schedule: monthly(1), effective: None };
    assert_eq!(sent(change, 20_000, ACCEPTED), []);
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
}

#[test]
fn a_transfer_sent_on_friday_counts_until_the_balance_is_tuesdays() {
    let sent = |balance_date: Option<Date>, read: Timestamp| {
        let mut database = world();
        send(
            &mut database,
            PaymentOrderKind::Transfer,
            &payment("Verein", CLUB, 5_000),
            None,
            at(nov(13), 17),
            ACCEPTED,
        );
        synced(&mut database, GIRO, read);
        database.account_mut(GIRO).unwrap().balance_date = balance_date;
        sure_on(&database, date_of(read)).len()
    };
    assert_eq!(sent(None, at(nov(15), 8)), 1);
    assert_eq!(sent(None, at(nov(16), 7)), 1, "on Monday morning it may not be booked yet");
    assert_eq!(sent(None, at(nov(17), 7)), 0);
    assert_eq!(sent(Some(nov(17)), at(nov(17), 7)), 0);
    assert_eq!(sent(Some(nov(16)), at(nov(17), 7)), 1, "the balance is still Monday's");
    assert_eq!(sent(Some(nov(13)), at(nov(28), 7)), 1);
    assert_eq!(sent(Some(nov(13)), at(nov(29), 7)), 0, "but not for ever");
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
    // A sync finds it out only later: the balance is still of before.
    let mut database = world();
    let sent = (ACCEPTED, Some(InstantStatus::InProcess));
    let id = send_from(&mut database, GIRO, PaymentOrderKind::InstantTransfer, &club, None, at(TODAY, 7), sent);
    assert_eq!(sure(&database).len(), 1);
    assert!(database.record_instant_status(id, InstantStatus::Failed, None, at(TODAY, 8)));
    assert_eq!(sure(&database), []);
}

#[test]
fn a_list_that_failed_or_was_cut_short_is_no_complete_one() {
    let rent = || standing(vec![listed(payment("Hausverwaltung", LANDLORD, 95_000), monthly(1))]);
    let mut database = world();
    let state = |database: &Database| {
        let outlook = outlook(database, TODAY, ReportScope::Account(GIRO));
        let lists: Vec<_> = outlook.lists.iter().map(|list| (list.complete, list.outdated)).collect();
        (lists, outlook.list_missing)
    };
    let connection = database.account_link(GIRO).unwrap().connection_id;
    let fail = |database: &mut Database| {
        let failed = HeldAttempt { day: TODAY, outcome: HeldOutcome::Failed };
        database.record_held_attempt(GIRO, connection, HeldKind::StandingOrders, failed);
    };
    assert_eq!(state(&database), (vec![], false), "nobody asked");
    fail(&mut database);
    assert_eq!(state(&database), (vec![], true));
    store_incomplete(&mut database, rent(), at(nov(9), 6));
    assert_eq!(state(&database), (vec![(false, false)], false));
    store(&mut database, GIRO, rent(), at(nov(10), 6));
    assert_eq!(state(&database), (vec![(true, false)], false));
    let mut failed = database.clone();
    fail(&mut failed);
    assert_eq!(state(&failed), (vec![(true, true)], false));
    // One cut short leaves the last one, and with it its payments.
    let cut = ReadHeldOrders { cut_short: true, ..a_list(&database, GIRO, standing(vec![]), at(TODAY, 6)) };
    assert_eq!(database.store_held_orders(GIRO, cut), crate::HeldStored::LastKept);
    assert_eq!(state(&database), (vec![(true, true)], false));
    assert_eq!(from(&database, TODAY), [(dec(1), -95_000)]);
    store(&mut database, GIRO, rent(), at(TODAY, 7));
    assert_eq!(state(&database), (vec![(true, false)], false), "read again");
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
fn copies_that_name_the_payees_differently_count_once() {
    for named_by_original in [true, false] {
        for mode in [PeriodMode::CalendarMonth, PeriodMode::Salary] {
            let (mut database, copy) = twice();
            database.set_period_mode(mode).unwrap();
            for month in 3..=10 {
                for account in [GIRO, copy] {
                    let salary = tx("ACME GmbH", Some(CLUB), 280_000, date(2026, month, 28));
                    let code = Some("153".to_string());
                    add(&mut database, Transaction { account_id: account, transaction_code: code, ..salary });
                }
            }
            let without = if named_by_original { copy } else { GIRO };
            for id in 1..=database.transactions.len() as u64 {
                let tx = database.transaction_mut(id).unwrap();
                if tx.account_id == without {
                    tx.counterparty_iban = None;
                }
            }
            for scope in [ReportScope::All, ReportScope::Account(GIRO), ReportScope::Account(copy)] {
                let outlook = Analysis::build(&database, TODAY).outlook(scope).unwrap().unwrap();
                let within = outlook.payments.iter().filter(|payment| payment.date <= dec(10));
                let mut coming: Vec<_> = within.map(|payment| payment.amount.minor()).collect();
                coming.sort_unstable();
                assert_eq!(coming, [-95_000, 280_000], "{named_by_original} {mode:?} {scope:?}");
            }
        }
    }
}

#[test]
fn a_copy_with_a_short_history_names_the_payee_of_all() {
    let without_iban = |database: &mut Database, copy: u64| {
        // The bank gave the copy the latest rent only.
        database.transactions.retain(|tx| tx.account_id == GIRO || tx.booking_date >= nov(1));
        let of_giro: Vec<u64> =
            database.transactions.iter().filter(|tx| tx.account_id == GIRO).map(|tx| tx.id).collect();
        for id in of_giro {
            database.transaction_mut(id).unwrap().counterparty_iban = None;
        }
        add(database, Transaction { account_id: copy, ..tx("Bakery", None, -500, nov(12)) });
    };
    let (mut database, copy) = twice();
    without_iban(&mut database, copy);
    for today in [TODAY, nov(20)] {
        assert_eq!(all(&database, today), [(dec(1), -95_000)], "{today:?}: nor is November's late");
    }
    // One name for two payees says nothing about the others.
    let one = |id: u64, account: u32, iban: Option<&str>, day| {
        let tx = Transaction { id, ..tx("Verein", iban, -700, day) };
        crate::reports::recurring::Occurrence::new(&tx, account, Counterpart::None, None).unwrap()
    };
    let payee_of_the_oldest = |second: &str| {
        let occurrences = vec![
            one(1, 0, None, date(2026, 9, 1)),
            one(2, 0, None, date(2026, 10, 1)),
            one(3, 0, None, nov(1)),
            one(4, 1, Some(second), date(2026, 10, 1)),
            one(5, 1, Some(CLUB), nov(1)),
            one(6, 1, Some(CLUB), nov(3)),
        ];
        let (single, _) = crate::reports::recurring::without_copies(occurrences, &[0, 0]);
        single.into_iter().find(|one| one.transaction == 1).unwrap().payee
    };
    assert_eq!(payee_of_the_oldest(CLUB), PayeeKey::Iban(CLUB.to_string()));
    assert_eq!(payee_of_the_oldest(LANDLORD), PayeeKey::Name("verein".to_string()));
}

/// The current account from files, which name payees only, with the insurance
/// of 300 € on 15 September and `earlier` days; and since 12 November linked,
/// with that payment and its IBAN. The insurance as the files name it.
fn insured(earlier: &[Date]) -> (Database, SeriesKey) {
    let mut database = world();
    database.account_links.clear();
    for day in earlier.iter().chain([&date(2026, 9, 15)]) {
        entry(&mut database, "Versicherung AG", None, -30_000, *day);
    }
    let copy = database.add_account("Other", "Giro again".to_string(), AccountType::Checking, eur(200_000));
    link(&mut database, copy, GIRO_IBAN, at(TODAY, 7));
    database.set_same_as(copy, Some(GIRO)).unwrap();
    for (name, iban, minor, day) in
        [("Versicherung AG", Some(CLUB), -30_000, date(2026, 9, 15)), ("Bakery", None, -500, nov(12))]
    {
        add(&mut database, Transaction { account_id: copy, ..tx(name, iban, minor, day) });
    }
    let payee = PayeeKey::Name(name_key("Versicherung AG"));
    (database, SeriesKey { payee, direction: Direction::Out, amount: eur(30_000) })
}

fn insurances(database: &Database) -> Vec<RecurringSeries> {
    let report = Analysis::build(database, TODAY).recurring(ReportScope::All).unwrap();
    report.series.into_iter().filter(|series| series.name == "Versicherung AG").collect()
}

#[test]
fn a_payment_marked_as_recurring_stays_so_when_a_copy_names_its_payee_differently() {
    let (mut database, key) = insured(&[]);
    let marked_on = database.transactions.iter().find(|tx| tx.amount == eur(-30_000)).unwrap().id;
    let mark = ManualRecurring {
        key: key.clone(),
        cadence: Cadence::Quarterly,
        next: None,
        transaction: marked_on,
        earlier: Vec::new(),
    };
    database.set_manual_recurring(None, mark.clone()).unwrap();
    let once = |database: &Database| {
        assert_eq!(all(database, TODAY), [(dec(15), -30_000)]);
        let insurances = insurances(database);
        assert_eq!(insurances.len(), 1);
        insurances[0].clone()
    };
    let series = once(&database);
    assert_eq!((&series.key, series.manual), (&key, Some(mark.clone())), "it can be changed and removed");
    // Marked on the other copy, too: one of the marks counts.
    let named_now = SeriesKey { payee: PayeeKey::Iban(CLUB.to_string()), ..key.clone() };
    let of_the_copy = database.transactions.iter().rfind(|tx| tx.amount == eur(-30_000)).unwrap().id;
    let again = ManualRecurring { key: named_now.clone(), transaction: of_the_copy, ..mark };
    database.set_manual_recurring(None, again).unwrap();
    assert_eq!(once(&database).key, named_now);
    assert!(database.remove_manual_recurring(&named_now));
    assert!(database.remove_manual_recurring(&key));
    assert_eq!(all(&database, TODAY), []);
}

#[test]
fn a_continued_payment_keeps_its_past_when_a_copy_that_names_its_payee_comes_or_goes() {
    for earlier in [vec![], vec![date(2026, 3, 15), date(2026, 6, 15)]] {
        let (mut both, key) = insured(&earlier);
        if earlier.is_empty() {
            let transaction = both.transactions.iter().find(|tx| tx.amount == eur(-30_000)).unwrap().id;
            let mark = ManualRecurring { key, cadence: Cadence::Quarterly, next: None, transaction, earlier: vec![] };
            both.set_manual_recurring(None, mark).unwrap();
        }
        entry(&mut both, "Neue AG", None, -40_000, nov(10));
        let changed = both.transactions.iter().find(|tx| tx.amount == eur(-40_000)).unwrap().id;
        let copy = both.accounts().map(|account| account.id).max().unwrap();
        let mut files = both.clone();
        files.remove_account(copy);
        // Continued with one or with both of the copies there.
        for database in [&files, &both] {
            let mut continued = database.clone();
            let analysis = Analysis::build(&continued, TODAY);
            let proposal = analysis.recurring_proposal(&[continued.transaction(changed).unwrap()]).unwrap();
            let candidates = analysis.recurring_candidates(&proposal);
            let old = candidates.into_iter().find(|series| series.name == "Versicherung AG").unwrap();
            let joined = analysis.joined(&proposal, old).unwrap();
            let marked = joined.manual(joined.cadence, eur(40_000), date(2027, 2, 10));
            continued.save_recurring(&joined, marked).unwrap();
            for shown in [&files, &both] {
                let mut shown = shown.clone();
                shown.report_settings = continued.report_settings.clone();
                assert_eq!(all(&shown, TODAY), [], "the old amount isn't expected any more");
                assert_eq!(insurances(&shown), []);
                let analysis = Analysis::build(&shown, TODAY);
                let series = analysis.series_of_transaction(changed).unwrap();
                assert_eq!(series.transactions.len(), earlier.len() + 2);
                assert_eq!((series.expected_amount, series.next_date), (eur(40_000), date(2027, 2, 10)));
                for insurance in shown.transactions.iter().filter(|tx| tx.amount == eur(-30_000)) {
                    assert_eq!(analysis.series_of_transaction(insurance.id), Some(series), "also of the copy");
                }
            }
        }
    }
}

#[test]
fn a_decision_about_a_series_stays_when_a_copy_names_its_payee_differently() {
    let (database, key) = insured(&[date(2026, 3, 15), date(2026, 6, 15)]);
    assert_eq!(all(&database, TODAY), [(dec(15), -30_000)]);
    for decision in [RecurringDecision::NotRecurring, RecurringDecision::Ended { last: date(2026, 9, 15) }] {
        let mut database = database.clone();
        database.set_recurring_override(key.clone(), Some(decision)).unwrap();
        assert_eq!(all(&database, TODAY), [], "{decision:?}");
        let listed = if decision == RecurringDecision::NotRecurring { 0 } else { 1 };
        assert_eq!(insurances(&database).len(), listed);
    }
}

#[test]
fn what_a_copy_of_three_is_found_to_be_is_kept() {
    let one = |id: u64, account: u32, iban: Option<&str>| {
        let tx = Transaction { id, ..tx("Verein", iban, -700, nov(3)) };
        crate::reports::recurring::Occurrence::new(&tx, account, Counterpart::None, None).unwrap()
    };
    // The third is the second by its name, and that one the first.
    let occurrences = vec![one(1, 0, Some(CLUB)), one(2, 1, None), one(3, 2, None)];
    let (single, copies) = crate::reports::recurring::without_copies(occurrences, &[0, 0, 0]);
    assert_eq!(single.len(), 1);
    assert_eq!(copies.same, std::collections::HashMap::from([(2, 1), (3, 1)]));
}

#[test]
fn a_copy_of_three_is_found_whatever_names_the_payee() {
    let one = |id: u64, account: u32, iban: Option<&str>| {
        let tx = Transaction { id, ..tx("Verein", iban, -700, nov(3)) };
        crate::reports::recurring::Occurrence::new(&tx, account, Counterpart::None, None).unwrap()
    };
    // The first and the last name the payee alike; the fourth account is
    // another one, and the last copy has a second payment.
    let occurrences = vec![
        one(1, 0, Some(CLUB)),
        one(2, 1, None),
        one(3, 2, Some(CLUB)),
        one(4, 3, Some(CLUB)),
        one(5, 2, None),
        one(6, 2, None),
    ];
    let (single, copies) = crate::reports::recurring::without_copies(occurrences, &[0, 0, 0, 3]);
    let mut copies = copies.same;
    let kept: Vec<u64> = single.iter().map(|one| one.transaction).collect();
    assert_eq!(kept.len(), 4, "three of the last copy, one of the other account: {kept:?}");
    assert_eq!(copies.len(), 2);
    assert!(copies.drain().all(|(copy, same)| !kept.contains(&copy) && kept.contains(&same)));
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
    assert_eq!((single.len(), copies.same.len()), (2, 1));
}

#[test]
fn two_payees_of_the_same_amount_on_a_day_are_paired_by_their_names() {
    let one = |id: u64, account: u32, name: &str, iban: Option<&str>| {
        let tx = Transaction { id, ..tx(name, iban, -700, nov(3)) };
        crate::reports::recurring::Occurrence::new(&tx, account, Counterpart::None, None).unwrap()
    };
    // The copies list them the other way round.
    let occurrences = vec![
        one(1, 0, "Verein", None),
        one(2, 0, "Musikschule", None),
        one(3, 1, "Musikschule", Some(CLUB)),
        one(4, 1, "VEREIN", Some(LANDLORD)),
    ];
    let (single, copies) = crate::reports::recurring::without_copies(occurrences, &[0, 0]);
    assert_eq!(single.len(), 2);
    let pairs = copies.same.iter().map(|(&copy, &same)| (copy.min(same), copy.max(same)));
    assert_eq!(pairs.collect::<std::collections::BTreeSet<_>>(), [(1, 4), (2, 3)].into());

    // One has neither name nor IBAN in common: it is the one left over.
    let occurrences = vec![
        one(1, 0, "Verein", None),
        one(2, 0, "Musikschule", None),
        one(3, 1, "Musikschule", Some(CLUB)),
        one(4, 1, "VEREIN 1900 E.V.", Some(LANDLORD)),
    ];
    let (single, copies) = crate::reports::recurring::without_copies(occurrences, &[0, 0]);
    assert_eq!((single.len(), copies.same.len()), (2, 2));
    assert!(copies.same.contains_key(&4) != copies.same.contains_key(&1));
    assert_eq!(copies.of(2), copies.of(3));
}

#[test]
fn what_is_found_by_payee_by_name_and_without_any_is_one() {
    let one = |id: u64, account: u32, name: &str, iban: Option<&str>| {
        let tx = Transaction { id, ..tx(name, iban, -700, nov(3)) };
        crate::reports::recurring::Occurrence::new(&tx, account, Counterpart::None, None).unwrap()
    };
    let occurrences = vec![
        one(1, 0, "Verein 1900", Some(LANDLORD)),
        one(2, 1, "Verein", Some(CLUB)),
        one(3, 2, "Verein", None),
        one(4, 3, "Verein", None),
    ];
    let (single, copies) = crate::reports::recurring::without_copies(occurrences, &[0, 0, 0, 0]);
    assert_eq!(single.len(), 1);
    let kept = single[0].transaction;
    assert_eq!(copies.same.len(), 3);
    assert!(copies.same.values().all(|&same| same == kept), "{:?}", copies.same);
}
