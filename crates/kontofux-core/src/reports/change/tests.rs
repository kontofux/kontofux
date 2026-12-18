/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// A period's change and its parts, on the concept's example ("Retirement":
// a savings account and a fund depot, a checking account elsewhere), on
// every case where a part can't be known, and on random histories.

use super::*;
use crate::depot::change::Unknown;
use crate::depot::{DepotSnapshot, EntrySource, PaymentLink, SecurityDraft, SnapshotPosition, SnapshotSource, Trade};
use crate::model::ReferenceChoice;
use crate::reports::PeriodMode;
use crate::{AccountType, BookingStatus, Database, Isin, Quantity, QuantityKind, Transaction};

const GIRO_IBAN: &str = "DE89370400440532013000";
const SAVINGS_IBAN: &str = "DE02120300000000202051";

fn day(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn dec(day_: u32) -> Date {
    day(2026, 12, day_)
}

fn today() -> Date {
    dec(18)
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

struct Example {
    database: Database,
    group: ReportScope,
    giro: u64,
    savings: u64,
    depot: u64,
    fund: u64,
}

/// A checking account in its own group; "Retirement" with a savings
/// account and a depot holding 200 fund units, worth 21.027,70 € on 27
/// November; periods from the 28th. No transactions yet.
fn accounts() -> Example {
    let mut database = Database::empty();
    let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    let savings = database.add_account("Retirement", "Provision".into(), AccountType::Savings, eur(0));
    let depot = database.add_account("Retirement", "Fund".into(), AccountType::Depot, eur(0));
    database.account_mut(giro).unwrap().iban = Some(GIRO_IBAN.into());
    database.account_mut(savings).unwrap().iban = Some(SAVINGS_IBAN.into());
    database.set_period_mode(PeriodMode::FixedDay(28)).unwrap();
    let fund = database
        .add_security(SecurityDraft {
            isin: Some(Isin::new("IE00B4L5Y983").unwrap()),
            wkn: None,
            name: "World Fund".into(),
            currency: Some(Currency::EUR),
            quantity_kind: QuantityKind::Units,
            kind: None,
        })
        .unwrap();
    let group = ReportScope::Group(database.group_of(depot).unwrap().id);
    let mut example = Example { database, group, giro, savings, depot, fund };
    // Some history, so the accounts' transfers count from the start.
    example.push(giro, "Employer", 300_000, day(2026, 10, 28));
    example.push(savings, "Bank", 700, day(2026, 10, 30));
    example.statement(depot, day(2026, 11, 27), 2_102_770, "200");
    example
}

impl Example {
    fn push(&mut self, account_id: u64, counterparty: &str, minor: i64, date: Date) -> u64 {
        self.push_tx(Transaction {
            account_id,
            counterparty: counterparty.into(),
            amount: eur(minor),
            booking_date: date,
            ..Transaction::default()
        })
    }

    fn push_tx(&mut self, mut tx: Transaction) -> u64 {
        tx.id = self.database.transactions.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let id = tx.id;
        self.database.transactions.push(tx);
        id
    }

    /// Both sides of a transfer from `from` to `to` (giro or savings).
    fn transfer(&mut self, from: u64, to: u64, minor: i64, date: Date) {
        let iban = |account| if account == self.giro { GIRO_IBAN } else { SAVINGS_IBAN };
        let (to_iban, from_iban) = (iban(to).to_string(), iban(from).to_string());
        self.push_tx(Transaction {
            account_id: from,
            counterparty: "Me".into(),
            counterparty_iban: Some(to_iban),
            amount: eur(-minor),
            booking_date: date,
            ..Transaction::default()
        });
        self.push_tx(Transaction {
            account_id: to,
            counterparty: "Me".into(),
            counterparty_iban: Some(from_iban),
            amount: eur(minor),
            booking_date: date,
            ..Transaction::default()
        });
    }

    fn statement(&mut self, depot: u64, as_of: Date, total: i64, units: &str) {
        let quantity = Quantity { kind: QuantityKind::Units, value: units.parse().unwrap() };
        let position = SnapshotPosition {
            security_id: self.fund,
            quantity,
            price: None,
            price_date: None,
            value: None,
            bank_cost_price: None,
            bank_purchase_date: None,
            extras: BankExtras::default(),
        };
        self.database
            .add_depot_snapshot(DepotSnapshot {
                account_id: depot,
                as_of,
                as_of_minutes: None,
                source: SnapshotSource::Bank,
                total: Some(eur(total)),
                incomplete: false,
                positions: vec![position],
                extras: BankExtras::default(),
            })
            .unwrap();
    }

    /// A purchase of `units` for `minor` on `date`, as the bank reports it.
    fn buy(&mut self, depot: u64, date: Date, units: &str, minor: Option<i64>, payment: PaymentLink) {
        self.entry(depot, date, EntryKind::Buy(self.trade(units, minor)), payment);
    }

    fn trade(&self, units: &str, minor: Option<i64>) -> Trade {
        Trade {
            quantity: Quantity { kind: QuantityKind::Units, value: units.parse().unwrap() },
            price: None,
            settlement: minor.map(eur),
            fees: None,
            taxes: None,
        }
    }

    fn entry(&mut self, depot: u64, date: Date, kind: EntryKind, payment: PaymentLink) {
        let id = self.database.security_entries.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
        self.database.security_entries.push(SecurityEntry {
            id,
            account_id: depot,
            security_id: self.fund,
            date,
            settlement_date: Some(date),
            kind,
            payment,
            source: EntrySource::Bank { key: [id as u8; 16], occurrence: 1 },
            state: EntryState::Counted,
            note: None,
            extras: BankExtras::default(),
        });
    }

    fn change(&self, scope: ReportScope) -> PeriodChange {
        let analysis = Analysis::build(&self.database, today());
        analysis.period_change(scope, analysis.current_period(scope)).unwrap().unwrap()
    }
}

/// The concept's example: 500,00 € come in from the checking account, the
/// savings account gets 7,60 € interest and buys fund units for 500,00 €;
/// the depot is worth 22.140,00 € on 16 December. `paid_by`: the account
/// whose payment is linked to the purchase.
fn example(paid_by: Paid) -> Example {
    let mut example = accounts();
    let (giro, savings, depot) = (example.giro, example.savings, example.depot);
    if paid_by != Paid::FromGiro {
        example.transfer(giro, savings, 50_000, dec(1));
    }
    example.push(savings, "Bank", 760, day(2026, 11, 30));
    let payment = match paid_by {
        Paid::FromSavings => PaymentLink::Chosen(example.push(savings, "Fund Company", -50_000, dec(2))),
        Paid::FromGiro => PaymentLink::Chosen(example.push(giro, "Fund Company", -50_000, dec(2))),
        Paid::Unlinked => {
            example.push(savings, "Fund Company", -50_000, dec(2));
            PaymentLink::Removed
        }
    };
    example.buy(depot, dec(1), "5", Some(50_000), payment);
    example.statement(depot, dec(16), 2_214_000, "205");
    example
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paid {
    FromSavings,
    FromGiro,
    Unlinked,
}

fn moved(moved_in: i64, moved_out: i64) -> Result<Moved, Gap> {
    Ok(Moved { moved_in: eur(moved_in), moved_out: eur(moved_out) })
}

fn gap(account: u64, reason: GapReason) -> Gap {
    Gap { account: Some(account), reason }
}

/// The parts add up to the change, to the cent.
fn assert_adds_up(change: &PeriodChange) {
    let total = change.change.as_ref().unwrap()[0].minor();
    let moved = change.moved.unwrap();
    let securities = change.securities.map_or(0, |gain| gain.unwrap().minor());
    let parts = moved.moved_in.minor() - moved.moved_out.minor() + change.income.minor() - change.spending.minor()
        + securities
        + change.still_booking.map_or(0, |rest| rest.minor());
    assert_eq!(parts, total, "{change:#?}");
}

#[test]
fn the_example_changes_by_1_119_90_euros_and_its_parts_add_up_to_the_cent() {
    let example = example(Paid::FromSavings);

    let change = example.change(example.group);

    assert_eq!(change.period.start, day(2026, 11, 28));
    assert_eq!(change.through, today());
    assert_eq!(change.change, Ok(vec![eur(111_990)]));
    assert_eq!(change.moved, moved(50_000, 0));
    assert_eq!((change.income, change.spending), (eur(760), eur(0)));
    assert_eq!(change.securities, Some(Ok(eur(61_230))));
    assert_eq!(change.still_booking, None, "nothing left over");
    assert_eq!(change.oldest_prices(), Some(dec(16)));
    assert_adds_up(&change);
}

#[test]
fn income_spending_and_money_moved_are_the_reports() {
    let example = example(Paid::FromSavings);
    let analysis = Analysis::build(&example.database, today());
    for scope in [example.group, ReportScope::All, ReportScope::Account(example.savings)] {
        let index = analysis.current_period(scope);
        let report = analysis.period_report(scope, index).unwrap().unwrap();

        let change = analysis.period_change(scope, index).unwrap().unwrap();

        assert_eq!((change.income, change.spending), (report.income, report.spending), "{scope:?}");
        assert_eq!(change.moved, moved(report.moved_in.minor(), report.moved_out.minor()), "{scope:?}");
    }
}

#[test]
fn a_purchase_paid_from_outside_the_group_is_money_moved_in() {
    let example = example(Paid::FromGiro);

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(111_990)]));
    assert_eq!(change.moved, moved(50_000, 0), "the depot's side of the checking account's payment");
    assert_eq!(change.securities, Some(Ok(eur(61_230))));
    assert_eq!(change.still_booking, None);
}

#[test]
fn all_accounts_see_only_income_and_the_securities_gain() {
    let example = example(Paid::FromSavings);

    let change = example.change(ReportScope::All);

    assert_eq!(change.change, Ok(vec![eur(-50_000 + 760 + 111_230)]));
    assert_eq!(change.moved, moved(0, 0));
    assert_eq!(change.securities, Some(Ok(eur(61_230))));
    assert_eq!(change.still_booking, None);
}

#[test]
fn a_selection_without_a_depot_has_no_securities() {
    let example = example(Paid::FromSavings);

    let change = example.change(ReportScope::Account(example.savings));

    assert_eq!(change.securities, None);
    assert_eq!(change.change, Ok(vec![eur(760)]));
    assert_eq!(change.moved, moved(50_000, 50_000), "in from the checking account, out to the depot");
    assert_eq!(change.still_booking, None);
}

// --- Every row of the table of what can't be known ---

#[test]
fn without_a_value_before_the_period_the_change_and_securities_are_unknown() {
    let mut example = example(Paid::FromSavings);
    example.database.depot_snapshots.retain(|snapshot| snapshot.as_of != day(2026, 11, 27));
    let depot = example.depot;
    example.statement(depot, day(2026, 11, 10), 2_000_000, "200");

    let change = example.change(example.group);

    let unknown = gap(depot, GapReason::Depot(Unknown::NoEarlierValue));
    assert_eq!((change.change, change.securities), (Err(unknown), Some(Err(unknown))));
    assert_eq!(change.moved, moved(50_000, 0), "shown");
    assert_eq!(change.still_booking, None);
}

#[test]
fn a_new_depot_explained_by_its_entries_started_from_nothing() {
    let mut example = accounts();
    example.database.depot_snapshots.clear();
    let (giro, depot) = (example.giro, example.depot);
    let paid = example.push(giro, "Fund Company", -50_000, dec(2));
    example.buy(depot, dec(1), "5", Some(50_000), PaymentLink::Chosen(paid));
    example.statement(depot, dec(16), 51_000, "5");

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(51_000)]));
    assert_eq!(change.moved, moved(50_000, 0));
    assert_eq!(change.securities, Some(Ok(eur(1_000))));
    assert_eq!(change.still_booking, None);
}

#[test]
fn without_new_prices_the_change_and_securities_are_unknown() {
    let mut example = example(Paid::FromSavings);
    example.database.depot_snapshots.retain(|snapshot| snapshot.as_of != dec(16));

    let change = example.change(example.group);

    let unknown = gap(example.depot, GapReason::Depot(Unknown::NoNewPrices(Some(day(2026, 11, 27)))));
    assert_eq!((change.change, change.securities), (Err(unknown), Some(Err(unknown))));
    assert_eq!(change.moved, moved(50_000, 0));
}

#[test]
fn a_value_some_days_before_the_period_counts_with_its_day() {
    let mut example = example(Paid::FromSavings);
    example.database.depot_snapshots.retain(|snapshot| snapshot.as_of != day(2026, 11, 27));
    let depot = example.depot;
    example.statement(depot, day(2026, 11, 20), 2_090_000, "200");

    let change = example.change(example.group);

    let (_, depot_change) = change.depots[0];
    assert_eq!(depot_change.values.map(|values| values.start_day), Ok(Some(day(2026, 11, 20))));
    assert_eq!(change.securities, Some(Ok(eur(2_214_000 - 2_090_000 - 50_000))));
    assert_adds_up(&change);
}

#[test]
fn depots_valued_on_different_days_name_the_oldest_prices() {
    let mut example = example(Paid::FromSavings);
    let broker = example.database.add_account("Retirement", "Broker".into(), AccountType::Depot, eur(0));
    example.statement(broker, day(2026, 11, 26), 100_000, "10");
    example.statement(broker, dec(12), 101_000, "10");

    let change = example.change(example.group);

    assert_eq!(change.oldest_prices(), Some(dec(12)));
    assert_eq!(change.securities, Some(Ok(eur(61_230 + 1_000))));
    assert_adds_up(&change);
}

#[test]
fn quantities_the_entries_do_not_explain_leave_the_securities_unknown() {
    let mut example = example(Paid::FromSavings);
    example.database.security_entries.clear();

    let change = example.change(example.group);

    assert!(change.change.is_ok());
    assert_eq!(change.securities, Some(Err(gap(example.depot, GapReason::Depot(Unknown::Unexplained)))));
    assert_eq!(change.still_booking, None);
}

#[test]
fn securities_transferred_in_leave_the_securities_unknown() {
    let mut example = example(Paid::FromSavings);
    let depot = example.depot;
    example.statement(depot, dec(16), 2_400_000, "215");
    let quantity = Quantity { kind: QuantityKind::Units, value: "10".parse().unwrap() };
    example.entry(depot, dec(5), EntryKind::TransferIn { quantity, cost: Some(eur(150_000)) }, PaymentLink::Open);

    let change = example.change(example.group);

    assert!(change.change.is_ok());
    assert!(change.moved.is_ok());
    assert_eq!(change.securities, Some(Err(gap(depot, GapReason::Depot(Unknown::Transferred)))));
}

#[test]
fn a_trade_without_amount_or_payment_leaves_money_moved_and_securities_unknown() {
    let mut example = accounts();
    let depot = example.depot;
    example.buy(depot, dec(1), "5", None, PaymentLink::Removed);
    example.statement(depot, dec(16), 2_214_000, "205");

    let change = example.change(example.group);

    assert!(change.change.is_ok());
    assert_eq!(change.moved, Err(gap(depot, GapReason::Unlinked)), "a group with cash accounts: its payer");
    assert_eq!(change.securities, Some(Err(gap(depot, GapReason::Depot(Unknown::AmountMissing)))));
    assert_eq!(change.still_booking, None);
    // With all accounts it was paid inside: it moves nothing, amount or not.
    assert!(example.change(ReportScope::All).moved.is_ok());
    // A group of only depots needs the amount that came in.
    let savings = example.savings;
    let other = example.database.add_group("Other").unwrap();
    example.database.place_account(savings, other, None).unwrap();
    assert_eq!(example.change(example.group).moved, Err(gap(depot, GapReason::AmountMissing)));
}

#[test]
fn an_incomplete_statement_leaves_the_change_and_securities_unknown() {
    let mut example = example(Paid::FromSavings);
    example.database.depot_snapshots.iter_mut().find(|snapshot| snapshot.as_of == dec(16)).unwrap().incomplete = true;

    let change = example.change(example.group);

    let unknown = gap(example.depot, GapReason::Depot(Unknown::Incomplete));
    assert_eq!((change.change, change.securities), (Err(unknown), Some(Err(unknown))));
    assert!(change.moved.is_ok());
}

#[test]
fn an_unlinked_purchase_paid_maybe_inside_leaves_money_moved_unknown() {
    let example = example(Paid::Unlinked);

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(111_990)]));
    assert_eq!(change.moved, Err(gap(example.depot, GapReason::Unlinked)));
    assert_eq!(change.securities, Some(Ok(eur(61_230))));
    assert_eq!(change.still_booking, None, "not known: no rest");
}

#[test]
fn an_unlinked_purchase_in_a_group_with_cash_accounts_is_never_taken_for_its_reference_accounts() {
    for reference in ["outside", "inside"] {
        let mut example = accounts();
        let (giro, savings, depot) = (example.giro, example.savings, example.depot);
        let payer = if reference == "outside" { giro } else { savings };
        example.database.account_mut(depot).unwrap().reference = ReferenceChoice::Account(payer);
        // Paid from the savings account, recognised by its text: internal.
        text_trade(&mut example, savings);
        example.buy(depot, dec(1), "5", Some(50_000), PaymentLink::Removed);
        example.statement(depot, dec(16), 2_214_000, "205");

        let change = example.change(example.group);

        assert_eq!(change.moved, Err(gap(depot, GapReason::Unlinked)), "reference {reference}: link it");
        assert_eq!((change.still_booking, change.unexplained), (None, None));
        assert_eq!(change.securities, Some(Ok(eur(61_230))));
    }
}

#[test]
fn in_a_group_of_only_depots_an_unlinked_purchase_is_money_moved_in() {
    let mut example = accounts();
    let depot = example.depot;
    let savings = example.savings;
    let other = example.database.add_group("Other").unwrap();
    example.database.place_account(savings, other, None).unwrap();
    example.buy(depot, dec(1), "5", Some(50_000), PaymentLink::Removed);
    example.statement(depot, dec(16), 2_214_000, "205");

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(111_230)]));
    assert_eq!(change.moved, moved(50_000, 0));
    assert_eq!((change.income, change.spending), (eur(0), eur(0)));
    assert_eq!(change.securities, Some(Ok(eur(61_230))));
    assert_eq!(change.still_booking, None);
}

/// A booking of `account` taken for a purchase of the fund by its text.
fn text_trade(example: &mut Example, account: u64) {
    example.push_tx(Transaction {
        account_id: account,
        counterparty: "Broker".into(),
        purpose: "Wertpapierabrechnung Kauf IE00B4L5Y983".into(),
        amount: eur(-50_000),
        booking_date: dec(2),
        ..Transaction::default()
    });
}

#[test]
fn a_trade_found_by_its_text_inside_the_selection_moves_nothing() {
    // The bank gives holdings only: no entry for the purchase.
    let mut example = accounts();
    let (savings, depot) = (example.savings, example.depot);
    text_trade(&mut example, savings);
    example.statement(depot, dec(16), 2_214_000, "205");

    let change = example.change(example.group);

    assert_eq!(change.moved, moved(0, 0), "internal: from the savings account into the fund");
    assert_eq!(change.securities, Some(Err(gap(depot, GapReason::Depot(Unknown::Unexplained)))));
    let all = example.change(ReportScope::All);
    assert_eq!(all.moved, moved(0, 0));
}

#[test]
fn with_all_accounts_an_unlinked_trade_paid_by_its_text_adds_up() {
    let mut example = accounts();
    let (savings, depot) = (example.savings, example.depot);
    text_trade(&mut example, savings);
    example.buy(depot, dec(1), "5", Some(50_000), PaymentLink::Removed);
    example.statement(depot, dec(16), 2_214_000, "205");

    let all = example.change(ReportScope::All);

    assert_eq!(all.moved, moved(0, 0));
    assert_eq!(all.securities, Some(Ok(eur(61_230))));
    assert_eq!((all.still_booking, all.unexplained), (None, None));
    assert_adds_up(&all);
}

#[test]
fn a_trade_found_by_its_text_outside_the_selection_leaves_money_moved_unknown() {
    let mut example = accounts();
    let (giro, depot) = (example.giro, example.depot);
    text_trade(&mut example, giro);
    example.statement(depot, dec(16), 2_214_000, "205");

    let change = example.change(example.group);

    assert_eq!(change.moved, Err(gap(giro, GapReason::TradeByText)), "it may have paid for the fund");
    assert_eq!(change.securities, Some(Err(gap(depot, GapReason::Depot(Unknown::Unexplained)))));
    assert!(change.change.is_ok());
    assert_eq!(change.still_booking, None);
    assert!(example.change(ReportScope::All).moved.is_ok(), "nothing is outside all accounts");
}

#[test]
fn what_an_unlinked_trade_leaves_over_is_named_after_it_not_as_still_being_booked() {
    // Paid by the savings account without a link, and not recognised as a
    // trade: the reports count the payment as spending.
    let example = example(Paid::Unlinked);

    let all = example.change(ReportScope::All);

    assert!(all.moved.is_ok(), "all accounts: paid inside Kontofux");
    assert_eq!(all.still_booking, None);
    assert_eq!(all.unexplained, Some((eur(50_000), gap(example.depot, GapReason::Unlinked))));
    let group = example.change(example.group);
    assert_eq!(group.moved, Err(gap(example.depot, GapReason::Unlinked)));
    assert_eq!((group.still_booking, group.unexplained), (None, None));
}

#[test]
fn more_than_one_currency_shows_the_change_per_currency_and_no_parts() {
    let mut example = example(Paid::FromSavings);
    let usd = Currency::new("USD").unwrap();
    let dollars = example.database.add_account("Retirement", "Dollars".into(), AccountType::Savings, Money::zero(usd));
    example.push_tx(Transaction {
        account_id: dollars,
        counterparty: "Bank".into(),
        amount: Money::from_minor(1_000, usd),
        booking_date: dec(3),
        ..Transaction::default()
    });

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(111_990), Money::from_minor(1_000, usd)]));
    let currencies = Gap { account: None, reason: GapReason::Currencies };
    assert_eq!((change.moved, change.securities), (Err(currencies), Some(Err(currencies))));
    assert_eq!(change.still_booking, None);
}

#[test]
fn what_is_still_being_booked_is_named_when_every_part_is_known() {
    let mut example = example(Paid::FromSavings);
    let savings = example.savings;
    // Dated after the period by the bank, already in the balance.
    example.push(savings, "Bank", 4_210, day(2027, 1, 4));
    // Pending, counted like booked ones: nothing left over for it.
    let pending = Transaction {
        account_id: savings,
        counterparty: "Shop".into(),
        amount: eur(-990),
        booking_date: dec(17),
        status: BookingStatus::Pending,
        ..Transaction::default()
    };
    example.push_tx(pending);

    let change = example.change(example.group);

    assert_eq!(change.still_booking, Some(eur(4_210)));
    assert_eq!(change.spending, eur(990));
    assert_adds_up(&change);
}

#[test]
fn a_past_period_counts_through_its_own_last_day() {
    let mut example = example(Paid::FromSavings);
    let (giro, depot) = (example.giro, example.depot);
    example.push(giro, "Employer", 300_000, day(2026, 11, 28));
    example.statement(depot, day(2026, 10, 27), 2_000_000, "200");
    let analysis = Analysis::build(&example.database, today());
    let scope = ReportScope::Account(giro);
    let index = analysis.current_period(scope) - 1;

    let change = analysis.period_change(scope, index).unwrap().unwrap();

    assert_eq!(change.through, day(2026, 11, 27));
    assert_eq!(change.change, Ok(vec![eur(300_000)]), "28 October's salary; 28 November's is the next period's");
}

// --- Random histories: when every part is known, nothing is left over ---

/// A small deterministic generator (xorshift).
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

#[test]
fn in_random_histories_the_parts_add_up_to_the_change_and_nothing_is_left_over() {
    for seed in 1..=60u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut example = accounts();
        let (giro, savings, depot) = (example.giro, example.savings, example.depot);
        let other = example.database.add_account("Partner", "Joint".into(), AccountType::Checking, eur(0));
        example.database.account_mut(other).unwrap().iban = Some("DE02500105170137075030".into());
        example.push(other, "Employer", 100_000, day(2026, 10, 28));
        let mut units: i64 = 200;
        let mut before = 0;
        for offset in 0..50 {
            let date = day(2026, 11, 1).add_days(offset);
            if date > today() {
                break;
            }
            if date == day(2026, 11, 28) {
                before = units;
            }
            let amount = 100 + random.below(90_000) as i64;
            match random.below(7) {
                0 => {
                    example.push(giro, "Employer", amount, date);
                }
                1 => {
                    example.push(giro, "Shop", -amount, date);
                }
                2 => {
                    example.push(savings, "Bank", amount / 100, date);
                }
                3 => {
                    let (from, to) = if random.below(2) == 0 { (giro, savings) } else { (savings, giro) };
                    example.transfer(from, to, amount, date);
                }
                4 => {
                    // To and from the partner's account, both sides.
                    let joint = "DE02500105170137075030".to_string();
                    example.push_tx(Transaction {
                        account_id: giro,
                        counterparty: "Joint".into(),
                        counterparty_iban: Some(joint),
                        amount: eur(-amount),
                        booking_date: date,
                        ..Transaction::default()
                    });
                    example.push_tx(Transaction {
                        account_id: other,
                        counterparty: "Me".into(),
                        counterparty_iban: Some(GIRO_IBAN.into()),
                        amount: eur(amount),
                        booking_date: date,
                        ..Transaction::default()
                    });
                }
                _ => {
                    let from = [giro, savings, other][random.below(3) as usize];
                    let bought = 1 + random.below(4) as i64;
                    let paid = example.push(from, "Fund Company", -amount, date);
                    example.buy(depot, date, &bought.to_string(), Some(amount), PaymentLink::Chosen(paid));
                    units += bought;
                }
            }
        }
        example.database.depot_snapshots.clear();
        let earlier = 1_900_000 + random.below(200_000) as i64;
        example.statement(depot, day(2026, 11, 27), earlier, &before.to_string());
        let value = 2_000_000 + random.below(500_000) as i64;
        example.statement(depot, today(), value, &units.to_string());
        let analysis = Analysis::build(&example.database, today());
        let groups: Vec<ReportScope> =
            example.database.account_groups.iter().map(|group| ReportScope::Group(group.id)).collect();
        let accounts = [giro, savings, depot, other].map(ReportScope::Account);
        for scope in [ReportScope::All].into_iter().chain(groups).chain(accounts) {
            let index = analysis.current_period(scope);
            let change = analysis.period_change(scope, index).unwrap().unwrap();
            // The Reports tab's money moved is the Overview's.
            let report = analysis.period_report(scope, index).unwrap().unwrap();
            let reported = Moved { moved_in: report.moved_in, moved_out: report.moved_out };
            assert_eq!(change.moved, report.moved_gap.map_or(Ok(reported), Err), "seed {seed}, {scope:?}");
            assert_eq!(
                report.left_over.minor(),
                report.income.minor() - report.spending.minor() + reported.moved_in.minor()
                    - reported.moved_out.minor()
            );
            assert_eq!(change.still_booking, None, "seed {seed}, {scope:?}: {change:#?}");
            assert!(change.moved.is_ok() && change.change.is_ok(), "seed {seed}, {scope:?}");
            assert_adds_up(&change);
        }
        assert!(before > 0, "the period starts inside the history");
    }
}

#[test]
fn a_savings_group_has_its_payments_in_per_period_what_is_usual_and_its_savings_plan() {
    let mut example = accounts();
    let (giro, savings, depot, group) = (example.giro, example.savings, example.depot, example.group);
    for month in 6..=12 {
        example.transfer(giro, savings, 50_000, day(2026, month, 1));
        let paid = example.push(savings, "Fund Company", -50_000, day(2026, month, 2));
        example.buy(depot, day(2026, month, 2), "5", Some(50_000), PaymentLink::Chosen(paid));
    }
    // A one-off in October doesn't change what is usual.
    example.transfer(giro, savings, 300_000, day(2026, 10, 5));
    let analysis = Analysis::build(&example.database, today());

    let trend = analysis.trend(group, usize::MAX).unwrap();
    let complete: Vec<i64> = trend.iter().filter(|point| point.complete).map(|point| point.moved.minor()).collect();
    assert!(complete.len() >= 3, "{complete:?}");
    assert!(complete.iter().all(|&moved| moved == 50_000 || moved == 350_000), "{complete:?}");
    let usual = analysis.usual(group).unwrap().unwrap();
    assert_eq!(usual.moved.amount, eur(50_000), "R5's usual: the one-off doesn't count");

    let recurring = analysis.recurring(group).unwrap();
    let plan =
        recurring.series.iter().find(|series| series.name == "Fund Company").expect("the savings plan is listed");
    assert!(plan.saving, "as savings, not a fixed cost");
    assert_eq!(plan.expected_amount, eur(50_000));
    assert_eq!(recurring.monthly_saved, eur(50_000));
    assert!(analysis.recurring(ReportScope::All).unwrap().series.iter().any(|series| series.name == "Fund Company"));
    assert!(
        !recurring.series.iter().any(|series| series.name == "Me"),
        "transfers between the user's accounts stay out"
    );
}

#[test]
fn a_purchase_between_the_earlier_statement_and_the_period_is_no_part_of_the_period() {
    let mut example = accounts();
    let (savings, depot) = (example.savings, example.depot);
    example.database.depot_snapshots.clear();
    example.statement(depot, day(2026, 11, 24), 2_000_000, "200");
    let paid = example.push(savings, "Fund Company", -50_000, day(2026, 11, 25));
    example.buy(depot, day(2026, 11, 25), "5", Some(50_000), PaymentLink::Chosen(paid));
    example.statement(depot, dec(16), 2_214_000, "205");

    let change = example.change(example.group);

    assert_eq!(change.change, Ok(vec![eur(2_214_000 - 2_000_000 - 50_000)]));
    assert_eq!(change.securities, Some(Ok(eur(2_214_000 - 2_000_000 - 50_000))), "since 24 November");
    assert_eq!(change.moved, moved(0, 0));
    assert_eq!(change.still_booking, None, "nothing is being booked");
    assert_eq!(change.depots[0].1.values.map(|values| values.start_day), Ok(Some(day(2026, 11, 24))));
}
