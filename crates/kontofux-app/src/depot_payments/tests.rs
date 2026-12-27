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

use super::*;
use kontofux_core::depot::{EntryDraft, SecurityDraft, Trade};
use kontofux_core::{AccountType, Decimal, Quantity, QuantityKind};

const GIRO: u64 = 1;
const DEPOT: u64 = 2;

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn usd(minor: i64) -> Money {
    Money::from_minor(minor, Currency::new("USD").unwrap())
}

fn tx(id: u64, minor: i64) -> Transaction {
    Transaction {
        id,
        account_id: GIRO,
        counterparty: "Broker".into(),
        amount: eur(minor),
        booking_date: day(5, 4),
        ..Transaction::default()
    }
}

#[test]
fn the_payment_row_says_what_the_entry_is_linked_to() {
    let text = || Some("Giro · 04.05.2026 · −10,00 €".to_string());
    let cases = [
        (PaymentLink::Chosen(1), text(), "Giro · 04.05.2026 · −10,00 €", true),
        (PaymentLink::Matched(1), text(), "Giro · 04.05.2026 · −10,00 € · found by Kontofux", true),
        (PaymentLink::Open, None, "None yet: Kontofux links it once the payment arrives", false),
        (PaymentLink::Removed, None, "None", false),
        (PaymentLink::Chosen(1), None, "None", true),
    ];
    for (payment, text, subtitle, can_remove) in cases {
        let row = payment_row(payment, text);
        assert_eq!(row, PaymentRow { subtitle: subtitle.into(), can_remove }, "{payment:?}");
    }
}

#[test]
fn removing_a_link_keeps_matching_away_only_from_one_the_entry_had() {
    let cases = [
        (PaymentLink::Open, PaymentLink::Open),
        (PaymentLink::Matched(3), PaymentLink::Removed),
        (PaymentLink::Chosen(3), PaymentLink::Removed),
        (PaymentLink::Removed, PaymentLink::Removed),
    ];
    for (original, expected) in cases {
        assert_eq!(removed_payment(original), expected, "{original:?}");
    }
}

#[test]
fn the_picker_looks_for_money_out_for_a_purchase_and_in_for_a_sale() {
    let cases = [
        (EntryChoice::Buy, Some(PaymentDirection::Out)),
        (EntryChoice::Sell, Some(PaymentDirection::In)),
        (EntryChoice::TransferIn, Some(PaymentDirection::Either)),
        (EntryChoice::TransferOut, Some(PaymentDirection::Either)),
        (EntryChoice::Split, None),
    ];
    for (choice, expected) in cases {
        assert_eq!(payment_direction(choice), expected, "{choice:?}");
    }
}

#[test]
fn the_picker_looks_around_the_settlement_date_else_the_trade_date() {
    let today = day(6, 15);
    let form = |date: &str, settled: &str| EntryForm {
        date: Entered::read(date),
        settlement_date: Entered::read(settled),
        ..EntryForm::default()
    };
    let cases = [
        (form("2026-06-01", "2026-06-03"), day(6, 3)),
        (form("2026-06-01", ""), day(6, 1)),
        (form("2026-06-01", "not a date"), day(6, 1)),
        (form("", ""), today),
    ];
    for (form, expected) in cases {
        assert_eq!(payment_day(&form, today), expected, "{form:?}");
    }
}

#[test]
fn a_transaction_is_named_by_its_counterparty_else_its_purpose() {
    let named = |counterparty: &str, purpose: &str| {
        transaction_title(&Transaction { counterparty: counterparty.into(), purpose: purpose.into(), ..tx(1, -1) })
    };
    assert_eq!(named(" Broker ", "Kauf"), "Broker");
    assert_eq!(named("", " Kauf "), "Kauf");
    assert_eq!(named(" ", ""), "Transaction");
}

#[test]
fn only_unlinked_transactions_with_an_amount_can_be_recorded_when_there_is_a_depot() {
    let label = |found| TransferLabel { account: None, incoming: false, found };
    let linked = label(TransferFound::DepotEntry);
    let moved = label(TransferFound::Pair);
    let cases = [
        (true, eur(-100), None, Some(RecordKind::Purchase)),
        (true, eur(100), None, Some(RecordKind::Sale)),
        (true, eur(-100), Some(&moved), Some(RecordKind::Purchase)),
        (true, eur(-100), Some(&linked), None),
        (true, eur(0), None, None),
        (false, eur(-100), None, None),
    ];
    for (has_depots, amount, transfer, expected) in cases {
        assert_eq!(record_kind(has_depots, amount, transfer), expected, "{amount:?} {transfer:?}");
    }
    assert_eq!(record_label(RecordKind::Purchase), "Record as Securities _Purchase…");
    assert_eq!(record_label(RecordKind::Sale), "Record as Securities _Sale…");
}

#[test]
fn recording_asks_for_a_depot_only_when_the_paying_account_leaves_a_choice() {
    // Depots (id, reference account), the paying account, what is offered.
    type Case<'a> = (&'a [(u64, Option<u64>)], u64, &'a [u64]);
    let cases: [Case; 5] = [
        (&[(6, None)], 1, &[6]),
        (&[(6, Some(1)), (7, None)], 1, &[6]),
        (&[(6, Some(3)), (7, Some(1)), (8, Some(1))], 1, &[7, 8, 6]),
        (&[(6, Some(3)), (7, None)], 1, &[6, 7]),
        (&[], 1, &[]),
    ];
    for (depots, account, expected) in cases {
        assert_eq!(record_depots(depots, account), expected, "{depots:?}");
    }
}

#[test]
fn a_recorded_transaction_prefills_kind_day_amount_and_payment() {
    let (choice, prefill) = record_start(&tx(9, -15_000), Currency::EUR);
    assert_eq!(choice, EntryChoice::Buy);
    assert_eq!(
        (prefill.date, prefill.settlement, prefill.payment),
        (Some(day(5, 4)), Some(eur(15_000)), PaymentLink::Chosen(9))
    );
    let (choice, prefill) = record_start(&tx(9, 20_000), Currency::EUR);
    assert_eq!((choice, prefill.settlement), (EntryChoice::Sell, Some(eur(20_000))));
    let foreign = Transaction { amount: usd(-1_000), ..tx(9, 0) };
    assert_eq!(record_start(&foreign, Currency::EUR).1.settlement, None, "another currency isn't the settlement");
}

#[test]
fn the_hint_names_transfers_first_then_payments() {
    let settings = Settings::default();
    assert_eq!(suggestions_hint(&[], 0, settings), None);
    assert_eq!(
        suggestions_hint(&[], 2, settings).as_deref(),
        Some("2 transactions may be payments of securities purchases or sales.")
    );
    let transfers = |ids: &[u64], moved| TransferSuggestion {
        key: kontofux_core::reports::PayeeKey::Name("max mustermann".into()),
        name: "Max Mustermann".into(),
        iban: None,
        reason: kontofux_core::reports::SuggestionReason::OwnName,
        transactions: ids.to_vec(),
        latest: day(5, 4),
        total: eur(0),
        moved,
    };
    let euros = [transfers(&[1, 2], eur(4_000_000)), transfers(&[3], eur(300_000))];
    let hint = suggestions_hint(&euros, 2, settings).unwrap();
    assert!(hint.starts_with("3 transactions (43.000,00 € in all) may have moved money"), "{hint}");
    let mixed = [transfers(&[1], eur(100)), transfers(&[2], usd(200))];
    assert!(suggestions_hint(&mixed, 0, settings).unwrap().starts_with("2 transactions (1,00 € + 2,00 $ in all)"));
}

#[test]
fn a_suggestion_names_the_entry_it_may_pay_for() {
    let mut database = Database::empty();
    database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    assert_eq!(database.add_account("Investments", "Broker".into(), AccountType::Depot, eur(0)), DEPOT);
    let share = database
        .add_security(SecurityDraft {
            isin: None,
            wkn: None,
            name: "Example Share".into(),
            currency: None,
            quantity_kind: QuantityKind::Units,
            kind: None,
        })
        .unwrap();
    let trade = Trade {
        quantity: Quantity { kind: QuantityKind::Units, value: Decimal::from_integer(1).unwrap() },
        price: None,
        settlement: Some(eur(15_000)),
        fees: None,
        taxes: None,
    };
    let draft = EntryDraft {
        security_id: share,
        date: day(5, 4),
        settlement_date: None,
        kind: EntryKind::Buy(trade),
        payment: PaymentLink::Removed,
        note: None,
    };
    let entry = database.add_security_entry(DEPOT, draft).unwrap();
    let paid = database.add_transaction(GIRO, tx(0, -15_000)).unwrap();
    let suggestion = |entry| DepotPaymentSuggestion {
        transaction: paid,
        depot: DEPOT,
        entry,
        date: day(5, 4),
        amount: eur(-15_000),
    };

    let transaction = database.transaction(paid).unwrap();
    let texts = suggestion_texts(&database, transaction, &suggestion(Some(entry)), Settings::default()).unwrap();
    assert_eq!(texts.title, "Broker");
    assert!(texts.subtitle.starts_with("Giro · "), "{}", texts.subtitle);
    assert!(texts.subtitle.ends_with("\nPaid for “Example Share” in “Broker”?"), "{}", texts.subtitle);
    assert_eq!(
        (texts.yes.as_str(), texts.no.as_str()),
        ("“Broker” Is a Securities Payment", "“Broker” Isn’t a Securities Payment")
    );
    let by_text = suggestion_texts(&database, transaction, &suggestion(None), Settings::default()).unwrap();
    assert!(by_text.subtitle.ends_with("\nA securities purchase in “Broker”?"), "{}", by_text.subtitle);
    let gone = DepotPaymentSuggestion { depot: 999, ..suggestion(None) };
    assert_eq!(suggestion_texts(&database, transaction, &gone, Settings::default()), None);
}

#[test]
fn a_payment_going_the_other_way_gives_way_when_the_type_changes() {
    let (paid, received) = (PaymentLink::Chosen(1), PaymentLink::Matched(2));
    let cases = [
        // (wanted, amount of its transaction, type, shown and saved)
        (paid, Some(-100), EntryChoice::Buy, paid),
        (paid, Some(-100), EntryChoice::Sell, PaymentLink::Open),
        (received, Some(100), EntryChoice::Sell, received),
        (received, Some(100), EntryChoice::Buy, PaymentLink::Open),
        (paid, Some(-100), EntryChoice::TransferOut, paid),
        (received, Some(100), EntryChoice::TransferIn, received),
        (paid, Some(0), EntryChoice::TransferIn, PaymentLink::Open),
        (paid, Some(-100), EntryChoice::Split, PaymentLink::Open),
        (paid, None, EntryChoice::Sell, paid),
        (PaymentLink::Removed, None, EntryChoice::Sell, PaymentLink::Removed),
        (PaymentLink::Open, None, EntryChoice::Split, PaymentLink::Open),
    ];
    for (wanted, amount, choice, expected) in cases {
        assert_eq!(effective_payment(wanted, amount, choice), expected, "{wanted:?} {amount:?} {choice:?}");
    }
}
