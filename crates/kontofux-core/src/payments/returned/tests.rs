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
    assert_eq!(db.earlier_return(1, &listed[0]).map(PaymentOrder::id), Some(sending));
    assert_eq!(db.add_payment_order(return_of(&listed[0]), NOW), Err(PaymentOrderError::AlreadyReturned));

    for state in [PaymentOrderState::Unknown, PaymentOrderState::Accepted] {
        let mut db = database();
        let id = ended(&mut db, &listed[0], state.clone());
        assert_eq!(db.earlier_return(1, &listed[0]).map(PaymentOrder::id), Some(id), "{state:?}");
        assert_eq!(db.add_payment_order(return_of(&listed[0]), NOW), Err(PaymentOrderError::AlreadyReturned));
        assert!(db.earlier_return(2, &listed[0]).is_none(), "another account");
    }
    let not_sent = PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None };
    for state in [PaymentOrderState::Rejected { reason: None }, not_sent, PaymentOrderState::Cancelled] {
        let mut db = database();
        ended(&mut db, &listed[0], state.clone());
        assert!(db.earlier_return(1, &listed[0]).is_none(), "{state:?}");
        assert!(db.add_payment_order(return_of(&listed[0]), NOW).is_ok(), "{state:?}");
    }
}

/// Refused by the check of the list and by the one before the order is stored.
fn is_blocked(db: &Database, debit: &ReturnableDebit) -> bool {
    let earlier = db.earlier_return(1, debit).is_some();
    assert_eq!(db.is_returned_again(&return_of(debit)), earlier);
    let stored = db.clone().add_payment_order(return_of(debit), NOW);
    assert_eq!(stored == Err(PaymentOrderError::AlreadyReturned), earlier);
    earlier
}

/// A bank may give a debit no id, or another one with each list.
#[test]
fn a_debit_is_recognised_by_its_data() {
    let mut db = database();
    ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    assert!(is_blocked(&db, &debit(None)));
    assert!(is_blocked(&db, &debit(Some("X-9"))), "it may be the same under a new id");

    let differing: [fn(&mut ReturnableDebit); 6] = [
        |debit| debit.details.booked_on = DAY.add_days(1),
        |debit| debit.payment.amount = eur(4_991),
        |debit| debit.payment.payee_iban = "DE53123456780000004300".into(),
        |debit| debit.payment.end_to_end_reference = Some("E2E-2".into()),
        |debit| debit.details.mandate_reference = Some("MANDAT-8".into()),
        |debit| debit.details.creditor_id = Some("DE41ZZZ08888888888".into()),
    ];
    for (index, change) in differing.into_iter().enumerate() {
        for id in [None, Some("D-1")] {
            let mut other = debit(id);
            change(&mut other);
            assert!(!is_blocked(&db, &other), "{index} {id:?}");
        }
    }
}

/// The bank may write the same text otherwise the next time: that may be the
/// same debit, but settles nothing.
#[test]
fn a_text_written_otherwise_blocks_but_settles_nothing() {
    let written = |reference: &str, mandate: &str| {
        let mut listed = debit(None);
        listed.payment.end_to_end_reference = Some(reference.into());
        listed.details.mandate_reference = Some(mandate.into());
        listed
    };
    let mut db = database();
    let id = ended(&mut db, &written("notprovided", "MANDAT 7"), PaymentOrderState::Unknown);
    for same in [written("NOTPROVIDED", "MANDAT  7"), written("E2E-1", "Mandat7"), written(" ", "MANDAT 7")] {
        assert!(is_blocked(&db, &same), "{:?}", same.details.mandate_reference);
    }
    assert!(!is_blocked(&db, &written("NOTPROVIDED", "MANDAT 8")));

    let returned =
        |mandate| ReturnableDebit { returned: true, returned_on: Some(TODAY), ..written("NOTPROVIDED", mandate) };
    assert!(!db.confirm_listed_returns(1, &[returned("MANDAT  7")], NOW));
    assert!(!db.confirm_listed_returns(1, &[returned("MANDAT 7"), written("", "mandat7")], NOW), "two may fit");
    let back = |mandate: &str| Transaction {
        end_to_end_reference: Some("notprovided".into()),
        mandate_reference: Some(mandate.into()),
        ..booking(4_990, TODAY)
    };
    db.add_transaction(1, long_ago()).unwrap();
    let mut otherwise = db.clone();
    otherwise.add_transaction(1, back("MANDAT  7")).unwrap();
    assert!(otherwise.reconcile_payment_orders(1, NOW).matched.is_empty());
    db.add_transaction(1, back("MANDAT 7")).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW).matched, [id]);
}

/// The account's first booking, from before any debit that can still come
/// back.
fn long_ago() -> Transaction {
    booking(-100, TODAY.add_days(-RETURNABLE_DAYS))
}

/// Two debits of one day, whose numbers the bank gave anew with the next list:
/// the first was returned as number 1 and is number 2 now.
#[test]
fn a_bank_that_numbers_each_list_anew_gets_no_debit_returned_twice() {
    let numbered = |id: &str, minor| {
        let mut listed = debit(Some(id));
        listed.payment.amount = eur(minor);
        listed
    };
    let mut db = database();
    let id = ended(&mut db, &numbered("1", 4_990), PaymentOrderState::Unknown);
    assert!(is_blocked(&db, &numbered("2", 4_990)), "the one returned");
    assert!(!is_blocked(&db, &numbered("1", 1_200)), "another one");
    let returned = ReturnableDebit { returned: true, returned_on: Some(TODAY), ..numbered("1", 1_200) };
    assert!(!db.confirm_listed_returns(1, &[returned, numbered("2", 4_990)], NOW));
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Unknown);
}

/// A debit the bank had only announced may be booked some days later.
#[test]
fn an_announced_debit_isnt_returned_again_once_it_is_booked() {
    let on = |days| {
        let mut listed = debit(None);
        listed.details.booked_on = TODAY.add_days(days);
        listed
    };
    let mut db = database();
    ended(&mut db, &on(2), PaymentOrderState::Accepted);
    assert!(is_blocked(&db, &on(2)) && is_blocked(&db, &on(3)) && is_blocked(&db, &on(1)));
    assert!(!is_blocked(&db, &on(2 + LATE_DAYS + 1)));
    let mut db = database();
    ended(&mut db, &on(0), PaymentOrderState::Unknown);
    assert!(is_blocked(&db, &on(1)), "announced for the day it was returned, booked on the next");
    let mut db = database();
    ended(&mut db, &on(-2), PaymentOrderState::Accepted);
    assert!(is_blocked(&db, &on(-2)) && !is_blocked(&db, &on(-1)), "a booked one stays where it is");
}

/// `database` with account 3, a copy of account 1.
fn with_a_copy() -> Database {
    let mut db = database();
    let copy = db.add_account("Bank", "Giro again".into(), AccountType::Checking, eur(0));
    db.set_same_as(copy, Some(1)).unwrap();
    db
}

/// The bank has the account once: what was returned from one copy isn't
/// returned from the other.
#[test]
fn each_copy_of_an_account_knows_the_returns_of_the_other() {
    let mut db = with_a_copy();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    let listed = debit(Some("D-1"));
    assert!(db.earlier_return(3, &listed).is_some());
    let again = PaymentOrder::for_returned_debit(3, &listed, ReturnReason::NoMandate, None, NOW).unwrap();
    assert_eq!(db.add_payment_order(again, NOW), Err(PaymentOrderError::AlreadyReturned));
    assert!(db.earlier_return(2, &listed).is_none());
    let booked = db.add_transaction(3, booking(-4_990, DAY)).unwrap();
    let elsewhere = db.add_transaction(2, booking(-4_990, DAY)).unwrap();
    assert_eq!(db.return_of_booking(booked).map(PaymentOrder::id), Some(id));
    assert!(db.return_of_booking(elsewhere).is_none());
    let returned = ReturnableDebit { returned: true, returned_on: Some(TODAY), ..listed };
    assert!(db.confirm_listed_returns(3, &[returned], NOW), "the list of the same account");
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
    assert_eq!(db.listed_debit_of(tx, &listed), None, "it may be the other booking's");
}

/// The list may lack the transaction's debit and have another creditor's of
/// the same day and amount: that nothing contradicts it is no proof.
#[test]
fn a_debit_that_names_nothing_the_booking_names_isnt_its_debit() {
    let bare = |change: fn(&mut Transaction)| {
        let mut tx = booking(-4_990, DAY);
        (tx.end_to_end_reference, tx.mandate_reference) = (None, None);
        change(&mut tx);
        tx
    };
    type Change = fn(&mut Transaction);
    let cases: [(Change, bool); 7] = [
        (|_| {}, false),
        (|tx| tx.counterparty = "Another creditor".into(), false),
        (|tx| tx.end_to_end_reference = Some("NOTPROVIDED".into()), false),
        (|tx| tx.counterparty = "SPORTVEREIN Muster ".into(), true),
        (|tx| tx.counterparty_iban = Some("DE02 1203 0000 0000 2020 51".into()), true),
        (|tx| tx.end_to_end_reference = Some("E2E-1".into()), true),
        (|tx| tx.mandate_reference = Some("MANDAT-7".into()), true),
    ];
    for (index, (change, expected)) in cases.into_iter().enumerate() {
        let mut db = database();
        let tx = db.add_transaction(1, bare(change)).unwrap();
        let listed = [debit(Some("D-1"))];
        assert_eq!(db.listed_debit_of(tx, &listed).is_some(), expected, "{index}");
        assert_eq!(db.booking_of_debit(1, &listed[0]).is_some(), expected, "{index}");
    }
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

/// Without ids, one with the same data that was returned earlier may be
/// listed, too.
#[test]
fn a_listed_return_settles_only_the_order_that_made_it() {
    let returned = |id, day| ReturnableDebit { returned: true, returned_on: day, ..debit(id) };
    let before = Some(TODAY.add_days(-1));
    let cases = [
        ("before the order", vec![returned(None, before)], false),
        ("before the order, same id", vec![returned(Some("D-1"), before)], false),
        ("neither id nor day", vec![returned(None, None)], false),
        ("two fit", vec![returned(None, Some(TODAY)), debit(None)], false),
        ("two were returned", vec![returned(None, before), returned(None, Some(TODAY))], false),
        ("by its day", vec![returned(None, Some(TODAY))], true),
        ("by its id", vec![returned(Some("D-1"), None)], true),
    ];
    for (what, listed, settles) in cases {
        let mut db = database();
        ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
        assert_eq!(db.confirm_listed_returns(1, &listed, NOW), settles, "{what}");
    }
}

#[test]
fn the_money_coming_back_settles_a_return() {
    let mut db = database();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    let others = [
        // Of another debit of the creditor's, which nothing in the credit says.
        Transaction { end_to_end_reference: Some("E2E-2".into()), ..booking(-4_990, TODAY) },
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

/// The debit of account 1 returned with unknown outcome, booked, and with
/// `others` as further bookings; whether `credit` settles the return.
fn settles(others: Vec<Transaction>, credit: Transaction) -> bool {
    let mut db = database();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    db.add_transaction(1, booking(-4_990, DAY)).unwrap();
    for other in others {
        db.add_transaction(1, other).unwrap();
    }
    db.add_transaction(1, credit).unwrap();
    let matched = !db.reconcile_payment_orders(1, NOW).matched.is_empty();
    assert_eq!(*db.payment_order(id).unwrap().state() == PaymentOrderState::Accepted, matched);
    matched
}

/// The creditor debits the same amount each month: another month's debit
/// coming back says nothing about this one.
#[test]
fn another_months_money_coming_back_settles_nothing() {
    let last_month = || booking(-4_990, DAY.add_days(-31));
    let of = |reference: Option<&str>, tx: Transaction| Transaction {
        end_to_end_reference: reference.map(str::to_owned),
        ..tx
    };
    let credit = |reference| of(reference, booking(4_990, TODAY));
    let october = || of(Some("E2E-0"), last_month());
    assert!(settles(vec![], credit(Some("E2E-1"))));
    assert!(settles(vec![october()], credit(Some("E2E-1"))), "the reference tells them apart");
    assert!(!settles(vec![], credit(Some("E2E-0"))), "of another debit, also of one not known here");
    assert!(settles(vec![long_ago()], credit(None)), "by the mandate, as nothing else could come back");
    assert!(!settles(vec![], credit(None)), "earlier debits may be missing here");
    let too_late = booking(-100, TODAY.add_days(1 - RETURNABLE_DAYS));
    assert!(!settles(vec![too_late], credit(None)));
    assert!(!settles(vec![long_ago(), october()], credit(None)), "it may be October's");
    let written_otherwise = Transaction { mandate_reference: Some("mandat-7".into()), ..october() };
    assert!(!settles(vec![long_ago(), written_otherwise], credit(None)), "also if written otherwise");
    assert!(!settles(vec![last_month()], credit(Some("E2E-1"))), "one reference for all months");
    assert!(!settles(vec![booking(-4_990, DAY)], credit(Some("E2E-1"))), "two on one day");
    let of_another_amount = Transaction { amount: eur(-5_990), ..last_month() };
    let too_old = booking(-4_990, DAY.add_days(-RETURNABLE_DAYS));
    let company = Transaction { counterparty_iban: Some("DE53123456780000004300".into()), ..booking(4_990, TODAY) };
    assert!(settles(vec![of_another_amount, too_old], credit(None)));
    assert!(!settles(vec![], company), "from another creditor");
    let creditor_id = |id: &str| Transaction { creditor_id: Some(id.into()), ..booking(4_990, TODAY) };
    assert!(settles(vec![], creditor_id("DE98ZZZ09999999999")));
    assert!(!settles(vec![], creditor_id("DE41ZZZ08888888888")), "from another creditor");
}

#[test]
fn a_copy_of_the_account_keeps_a_return_in_doubt() {
    let mut db = with_a_copy();
    ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    db.add_transaction(3, booking(4_990, TODAY)).unwrap();
    assert!(db.reconcile_payment_orders(3, NOW).matched.is_empty(), "the order isn't of this copy");
    assert!(db.reconcile_payment_orders(1, NOW).matched.is_empty());

    // Another month's debit only the copy has.
    let mut db = with_a_copy();
    ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    db.add_transaction(3, booking(-4_990, DAY.add_days(-31))).unwrap();
    db.add_transaction(1, booking(4_990, TODAY)).unwrap();
    assert!(db.reconcile_payment_orders(1, NOW).matched.is_empty());

    // Both copies have the debit itself.
    let mut db = with_a_copy();
    let id = ended(&mut db, &debit(Some("D-1")), PaymentOrderState::Unknown);
    for account in [1, 3] {
        db.add_transaction(account, booking(-4_990, DAY)).unwrap();
        db.add_transaction(account, booking(4_990, TODAY)).unwrap();
    }
    assert_eq!(db.reconcile_payment_orders(1, NOW).matched, [id]);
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
