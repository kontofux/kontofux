/* payments/returned/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::model::{AccountType, NotSentReason};
use crate::payments::{PaymentOrderError, PaymentOutcome};
use kontofux_model::{BookingStatus, Currency};

/// 2026-11-16 12:00 UTC.
const NOW: Timestamp = Timestamp(1_794_830_400);
const DAY: Date = Date::new(2026, 11, 10).unwrap();
const TODAY: Date = Date::new(2026, 11, 16).unwrap();

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn debit(id: Option<&str>) -> ReturnableDebit {
    ReturnableDebit {
        payment: HeldPayment {
            payee_name: "Sportverein Muster".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: Some("BYLADEM1001".into()),
            amount: eur(4_990),
            purpose: "Beitrag\nNovember".into(),
            end_to_end_reference: Some("E2E-1".into()),
        },
        details: DebitDetails {
            booked_on: DAY,
            booked_time: crate::extras::TimeOfDay::new(45_296, None).ok(),
            bank_id: id.map(str::to_owned),
            transaction_code: Some("NDDT+105".into()),
            mandate_reference: Some("MANDAT-7".into()),
            creditor_id: Some("DE98ZZZ09999999999".into()),
            value_date: Some(DAY.add_days(1)),
        },
        returned: false,
        returned_on: None,
    }
}

fn database() -> Database {
    let mut db = Database::empty();
    db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    db.add_account("Bank", "Other".into(), AccountType::Checking, eur(0));
    db
}

fn return_of(debit: &ReturnableDebit) -> PaymentOrder {
    PaymentOrder::for_returned_debit(1, debit, ReturnReason::Disputed, None, NOW).unwrap()
}

fn ended(db: &mut Database, debit: &ReturnableDebit, state: PaymentOrderState) -> u64 {
    let id = db.add_payment_order(return_of(debit), NOW).unwrap();
    let outcome = PaymentOutcome {
        state,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: BankExtras::default(),
    };
    db.record_payment_outcome(id, outcome, NOW).unwrap();
    id
}

fn booking(minor: i64, date: Date) -> Transaction {
    Transaction {
        amount: eur(minor),
        booking_date: date,
        status: BookingStatus::Booked,
        end_to_end_reference: Some("E2E-1".into()),
        mandate_reference: Some("MANDAT-7".into()),
        transaction_code: Some(if minor < 0 { "105" } else { "108" }.into()),
        ..Transaction::default()
    }
}

#[test]
fn a_return_keeps_everything_the_bank_listed() {
    let bare = ReturnableDebit {
        payment: HeldPayment {
            payee_name: String::new(),
            payee_iban: String::new(),
            payee_bic: None,
            end_to_end_reference: None,
            ..debit(None).payment
        },
        details: DebitDetails {
            booked_on: DAY,
            booked_time: None,
            bank_id: Some("D-2".into()),
            transaction_code: None,
            mandate_reference: None,
            creditor_id: None,
            value_date: None,
        },
        ..debit(None)
    };
    for (listed, reason) in [(debit(Some("D-1")), ReturnReason::Disputed), (bare, ReturnReason::NoMandate)] {
        let order = PaymentOrder::for_returned_debit(1, &listed, reason, Some(3), NOW).unwrap();
        assert_eq!(*order.state(), PaymentOrderState::Validated);
        assert_eq!(order.debit_to_return(), Some((listed.payment, listed.details, reason)));
        assert_eq!(order.returned_transaction(), Some(3));
        assert!(!order.pays() && !order.is_transfer());
    }
}

#[test]
fn a_debit_the_list_rules_out_makes_no_order() {
    let make = |debit: &ReturnableDebit| PaymentOrder::for_returned_debit(1, debit, ReturnReason::Disputed, None, NOW);
    let returned = ReturnableDebit { returned: true, ..debit(Some("D-1")) };
    assert_eq!(make(&returned), Err(NotReturnable::Returned));
    let mut company = debit(Some("D-1"));
    company.details.transaction_code = Some("NDDT+104".into());
    assert_eq!(make(&company), Err(NotReturnable::BusinessToBusiness));
}

#[test]
fn a_debit_isnt_returned_again_while_a_return_of_it_may_stand() {
    let listed = [debit(Some("D-1"))];
    let mut db = database();
    let sending = db.add_payment_order(return_of(&listed[0]), NOW).unwrap();
    assert_eq!(db.earlier_return(1, &listed[0], &listed).map(PaymentOrder::id), Some(sending));
    assert_eq!(db.add_payment_order(return_of(&listed[0]), NOW), Err(PaymentOrderError::AlreadyReturned));

    for state in [PaymentOrderState::Unknown, PaymentOrderState::Accepted] {
        let mut db = database();
        let id = ended(&mut db, &listed[0], state.clone());
        assert_eq!(db.earlier_return(1, &listed[0], &listed).map(PaymentOrder::id), Some(id), "{state:?}");
        assert_eq!(db.add_payment_order(return_of(&listed[0]), NOW), Err(PaymentOrderError::AlreadyReturned));
        assert!(db.earlier_return(2, &listed[0], &listed).is_none(), "another account");
    }
    let not_sent = PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None };
    for state in [PaymentOrderState::Rejected { reason: None }, not_sent, PaymentOrderState::Cancelled] {
        let mut db = database();
        ended(&mut db, &listed[0], state.clone());
        assert!(db.earlier_return(1, &listed[0], &listed).is_none(), "{state:?}");
        assert!(db.add_payment_order(return_of(&listed[0]), NOW).is_ok(), "{state:?}");
    }
}

/// A bank may give a debit no id, or another one with each list.
#[test]
fn a_debit_is_recognised_by_its_data_too() {
    let mut db = database();
    ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    let (unnamed, renamed) = (debit(None), debit(Some("X-9")));
    assert!(db.earlier_return(1, &unnamed, std::slice::from_ref(&unnamed)).is_some());
    assert_eq!(db.add_payment_order(return_of(&unnamed), NOW), Err(PaymentOrderError::AlreadyReturned));
    assert!(db.earlier_return(1, &renamed, std::slice::from_ref(&renamed)).is_some(), "the old id is gone");
    let both = [debit(Some("D-1")), renamed.clone()];
    assert!(db.earlier_return(1, &renamed, &both).is_none(), "two debits with the same data");

    let differing: [fn(&mut ReturnableDebit); 5] = [
        |debit| debit.details.booked_on = DAY.add_days(1),
        |debit| debit.payment.amount = eur(4_991),
        |debit| debit.payment.payee_iban = "DE53123456780000004300".into(),
        |debit| debit.payment.end_to_end_reference = Some("E2E-2".into()),
        |debit| debit.details.mandate_reference = Some("MANDAT-8".into()),
    ];
    for (index, change) in differing.into_iter().enumerate() {
        let mut other = debit(None);
        change(&mut other);
        assert!(db.earlier_return(1, &other, std::slice::from_ref(&other)).is_none(), "{index}");
    }
}

#[test]
fn only_a_booked_consumer_debit_may_be_returnable() {
    let company = Transaction { transaction_code: Some("104".into()), ..booking(-4_990, DAY) };
    let unmandated = |code: &str| Transaction {
        mandate_reference: None,
        transaction_code: Some(code.into()),
        ..booking(-4_990, DAY)
    };
    let cases = [
        (booking(-4_990, DAY), true),
        (unmandated("105"), true),
        (Transaction { transaction_code: None, ..booking(-4_990, DAY) }, true),
        (unmandated("116"), false),
        (company, false),
        (booking(4_990, DAY), false),
        (Transaction { status: BookingStatus::Pending, ..booking(-4_990, DAY) }, false),
        (Transaction { return_reason: Some("MD06".into()), ..booking(-4_990, DAY) }, false),
    ];
    let mut db = database();
    for (index, (tx, expected)) in cases.into_iter().enumerate() {
        let id = db.add_transaction(1, tx).unwrap();
        assert_eq!(db.is_returnable_debit(id), expected, "{index}");
    }
    assert!(!db.is_returnable_debit(999));
}

#[test]
fn a_booking_and_a_listed_debit_belong_together_only_if_nothing_else_fits() {
    let mut db = database();
    let tx = db.add_transaction(1, booking(-4_990, DAY)).unwrap();
    let mut elsewhere = debit(Some("D-2"));
    elsewhere.details.booked_on = DAY.add_days(1);
    let listed = [elsewhere, debit(Some("D-1"))];
    assert_eq!(db.listed_debit_of(tx, &listed), Some(&listed[1]));
    assert_eq!(db.booking_of_debit(1, &listed[1]), Some(tx));
    assert_eq!(db.booking_of_debit(2, &listed[1]), None);
    assert_eq!(db.booking_of_debit(1, &listed[0]), None);
    let twins = [debit(Some("D-1")), debit(Some("D-2"))];
    assert_eq!(db.listed_debit_of(tx, &twins), None, "two fit");
    db.add_transaction(1, booking(-4_990, DAY)).unwrap();
    assert_eq!(db.booking_of_debit(1, &listed[1]), None, "two fit");
}

#[test]
fn the_list_confirms_a_return_of_unknown_outcome_but_never_denies_one() {
    let mut db = database();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    let state = |db: &Database| db.payment_order(id).unwrap().state().clone();
    assert!(!db.confirm_listed_returns(1, &[debit(Some("D-1"))], NOW));
    assert_eq!(state(&db), PaymentOrderState::Unknown);
    let returned = |id| ReturnableDebit { returned: true, returned_on: Some(TODAY), ..debit(Some(id)) };
    assert!(!db.confirm_listed_returns(1, &[returned("X-9")], NOW), "another one with the same data");
    assert!(!db.confirm_listed_returns(2, &[returned("D-1")], NOW), "another account");
    assert!(db.confirm_listed_returns(1, &[returned("D-1")], NOW));
    assert_eq!(state(&db), PaymentOrderState::Accepted);
    assert!(!db.confirm_listed_returns(1, &[returned("D-1")], NOW));
}

#[test]
fn the_money_coming_back_settles_a_return() {
    let mut db = database();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    let others = [
        booking(-4_990, TODAY),
        booking(4_991, TODAY),
        booking(4_990, TODAY.add_days(-2)),
        Transaction { transaction_code: Some("166".into()), ..booking(4_990, TODAY) },
        Transaction {
            end_to_end_reference: Some("NOTPROVIDED".into()),
            mandate_reference: None,
            ..booking(4_990, TODAY)
        },
        Transaction { status: BookingStatus::Pending, ..booking(4_990, TODAY) },
    ];
    for other in others {
        db.add_transaction(1, other).unwrap();
    }
    db.add_transaction(2, booking(4_990, TODAY)).unwrap();
    assert!(db.reconcile_payment_orders(1, NOW).matched.is_empty());
    let back = db.add_transaction(1, booking(4_990, TODAY)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW).matched, [id]);
    let order = db.payment_order(id).unwrap();
    assert_eq!((order.state(), order.matched_transaction_id()), (&PaymentOrderState::Accepted, Some(back)));
}

#[test]
fn money_that_fits_two_returns_settles_neither() {
    let mut db = database();
    let next = |id: &str, day| {
        let mut debit = debit(Some(id));
        debit.details.booked_on = day;
        debit
    };
    ended(&mut db, &next("D-1", DAY), PaymentOrderState::Unknown);
    ended(&mut db, &next("D-2", DAY.add_days(1)), PaymentOrderState::Accepted);
    db.add_transaction(1, booking(4_990, TODAY)).unwrap();
    assert!(db.reconcile_payment_orders(1, NOW).matched.is_empty());
}
