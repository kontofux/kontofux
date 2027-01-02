/* payments/trusted/tests.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::model::NotSentReason;
use crate::payments::{PaymentOrderError, PaymentOutcome};
use crate::{BackendId, ConnectionKind, FinTsPinTan};

const NOW: Timestamp = Timestamp(1_794_830_400);
const IBAN: &str = "DE02120300000000202051";
const OTHER_IBAN: &str = "DE89370400440532013000";

fn details(entry_name: &str) -> TrustedPayeeDetails {
    TrustedPayeeDetails {
        entry_name: entry_name.into(),
        name: "Max Vermieter".into(),
        iban: IBAN.into(),
        bic: Some("BYLADEM1001".into()),
    }
}

fn entry(id: &str, entry_name: &str) -> TrustedPayee {
    let TrustedPayeeDetails { entry_name, name, iban, bic } = details(entry_name);
    TrustedPayee { id: id.into(), entry_name: Some(entry_name), name: Some(name), iban: Some(iban), bic }
}

fn bare(id: &str) -> TrustedPayee {
    TrustedPayee { id: id.into(), entry_name: None, name: None, iban: None, bic: None }
}

fn add(entry_name: &str) -> TrustedPayeeOrder {
    TrustedPayeeOrder::Add(details(entry_name))
}

fn rename(from: TrustedPayee, to: &str) -> TrustedPayeeOrder {
    TrustedPayeeOrder::Change { entry: from, details: details(to) }
}

fn complete(entries: &[TrustedPayee]) -> TrustedPayeeList<'_> {
    TrustedPayeeList { entries, complete: true }
}

/// Two logins.
fn database() -> (Database, u64, u64) {
    let mut db = Database::empty();
    let mut add = |user: &str| {
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: user.into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some(user.into()))
    };
    let (first, second) = (add("one"), add("two"));
    (db, first, second)
}

/// The order given while the bank listed `before`, with this outcome.
fn given(
    db: &mut Database,
    connection: u64,
    order: &TrustedPayeeOrder,
    before: TrustedPayeeList<'_>,
    state: PaymentOrderState,
) -> u64 {
    let order = PaymentOrder::for_trusted_payee(connection, order, Some(before), NOW).unwrap();
    let id = db.add_payment_order(order, NOW).unwrap();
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

#[test]
fn an_order_keeps_everything_it_names() {
    let listed = [entry("1", "Miete"), bare("2")];
    let without_bic = TrustedPayeeOrder::Add(TrustedPayeeDetails { bic: None, ..details("Wohnung") });
    for order in [
        add("Wohnung"),
        without_bic,
        rename(listed[0].clone(), "Wohnung"),
        rename(listed[1].clone(), "Wohnung"),
        TrustedPayeeOrder::Remove(listed[0].clone()),
        TrustedPayeeOrder::Remove(listed[1].clone()),
    ] {
        let given = PaymentOrder::for_trusted_payee(7, &order, Some(complete(&listed)), NOW).unwrap();
        assert_eq!(*given.state(), PaymentOrderState::Validated);
        assert_eq!(given.trusted_payee_order().as_ref(), Some(&order));
        assert_eq!((given.login_connection(), given.account_id()), (Some(7), 0));
        assert_eq!(given.amount(), Money::zero(Currency::EUR));
        assert!(given.is_without_account() && !given.pays() && !given.is_transfer());
        let bytes = postcard::to_allocvec(&given).unwrap();
        let read: PaymentOrder = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(read.trusted_payee_order(), Some(order), "as stored");
    }
}

#[test]
fn an_order_fits_the_list_the_user_saw() {
    let listed = [entry("1", "Miete"), entry("2", "Wohnung")];
    let make = |order: &TrustedPayeeOrder, list: &[TrustedPayee]| {
        PaymentOrder::for_trusted_payee(7, order, Some(complete(list)), NOW).map(drop)
    };
    assert_eq!(make(&add("Miete"), &listed), Err(TrustedPayeeRefusal::AlreadyListed));
    assert_eq!(make(&rename(listed[0].clone(), "Wohnung"), &listed), Err(TrustedPayeeRefusal::AlreadyListed));
    assert_eq!(make(&rename(listed[0].clone(), "Miete"), &listed), Err(TrustedPayeeRefusal::Invalid));
    assert_eq!(make(&rename(listed[0].clone(), "Garage"), &listed), Ok(()));
    for order in [rename(listed[0].clone(), "Garage"), TrustedPayeeOrder::Remove(listed[0].clone())] {
        assert_eq!(make(&order, &listed[1..]), Err(TrustedPayeeRefusal::NotListed));
        // The id is another entry's now.
        assert_eq!(make(&order, &[entry("1", "Wohnung")]), Err(TrustedPayeeRefusal::NotListed));
        assert_eq!(make(&order, &[listed[0].clone(), listed[0].clone()]), Err(TrustedPayeeRefusal::NotListed));
    }
}

/// Without a list read since the last order an entry may be added twice, and
/// nothing could ever show that it was.
#[test]
fn nothing_is_ordered_without_a_list() {
    let old = entry("1", "Miete");
    for order in [add("Wohnung"), rename(old.clone(), "Wohnung"), TrustedPayeeOrder::Remove(old)] {
        let refused = PaymentOrder::for_trusted_payee(7, &order, None, NOW).map(drop);
        assert_eq!(refused, Err(TrustedPayeeRefusal::NoList), "{order:?}");
    }
}

/// An entry without a BIC says the details with one, too. That is the entry
/// being changed, no other.
#[test]
fn a_bic_can_be_added_to_an_entry() {
    let without = TrustedPayee { bic: None, ..entry("1", "Miete") };
    let order = TrustedPayeeOrder::Change { entry: without.clone(), details: details("Miete") };
    let make = |list: &[TrustedPayee]| PaymentOrder::for_trusted_payee(7, &order, Some(complete(list)), NOW).map(drop);
    assert_eq!(make(std::slice::from_ref(&without)), Ok(()));
    assert_eq!(make(&[without, entry("2", "Miete")]), Err(TrustedPayeeRefusal::AlreadyListed));
}

/// The form fills in the BIC once it is looked up: the same order again has
/// one.
#[test]
fn an_order_with_the_bic_added_is_the_same_one() {
    let without = TrustedPayeeOrder::Add(TrustedPayeeDetails { bic: None, ..details("Miete") });
    let list = [entry("1", "Miete")];
    for (first, second) in [(&without, &add("Miete")), (&add("Miete"), &without)] {
        let (mut db, login, _) = database();
        given(&mut db, login, first, complete(&[]), PaymentOrderState::Unknown);
        let again = PaymentOrder::for_trusted_payee(login, second, Some(complete(&[])), NOW).unwrap();
        assert_eq!(db.add_payment_order(again, NOW), Err(PaymentOrderError::SameOrderOpen));
        assert!(db.confirm_trusted_payees(login, complete(&list), NOW), "the one order");

        // One entry doesn't show that both were carried out.
        let (mut db, login, _) = database();
        given(&mut db, login, first, complete(&[]), PaymentOrderState::Accepted);
        given(&mut db, login, second, complete(&[]), PaymentOrderState::Unknown);
        assert!(!db.confirm_trusted_payees(login, complete(&list), NOW));
    }
}

/// The list is the login's: what its connection is, or whether it was set up
/// again, makes no difference.
#[test]
fn an_open_order_counts_for_its_login_through_any_connection() {
    let (mut db, first, second) = database();
    let listed = [entry("1", "Miete")];
    let order = |connection| PaymentOrder::for_trusted_payee(connection, &add("Miete"), Some(complete(&[])), NOW);
    let add_again = |db: &mut Database, kind: ConnectionKind| {
        db.add_bank_connection("Again".into(), kind, BackendId::new("fake").unwrap(), Some("again".into()))
    };
    let id = given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Unknown);
    let kind = db.bank_connection(first).unwrap().kind.clone();
    let mut other_bank = kind.clone();
    other_bank.fints_mut().unwrap().bank_code = "50010517".into();
    let same = add_again(&mut db, kind.clone());
    let other_bank = add_again(&mut db, other_bank);
    assert!(db.open_trusted_payee_order(&order(same).unwrap()).is_some());
    assert!(db.has_open_trusted_payee_order(same));
    for other in [second, other_bank] {
        assert!(db.open_trusted_payee_order(&order(other).unwrap()).is_none());
        assert!(
            !db.has_open_trusted_payee_order(other)
                && !db.clone().confirm_trusted_payees(other, complete(&listed), NOW)
        );
    }
    assert!(db.clone().confirm_trusted_payees(same, complete(&listed), NOW), "the login's list shows it");

    // Without its connection nobody can tell whose list it was on.
    db.remove_bank_connection(same);
    db.remove_bank_connection(first);
    let again = add_again(&mut db, kind);
    for connection in [again, second] {
        assert_eq!(
            db.clone().add_payment_order(order(connection).unwrap(), NOW),
            Err(PaymentOrderError::SameOrderOpen)
        );
        assert!(!db.confirm_trusted_payees(connection, complete(&listed), NOW));
        assert!(!db.has_open_trusted_payee_order(connection));
    }
    db.resolve_unknown_payment(id, false, NOW).unwrap();
    assert!(db.add_payment_order(order(again).unwrap(), NOW).is_ok(), "the user checked");
}

#[test]
fn nothing_is_ordered_again_while_the_outcome_is_unknown() {
    let (mut db, first, second) = database();
    given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Unknown);
    let again = |connection, order: &TrustedPayeeOrder, listed: &[TrustedPayee]| {
        PaymentOrder::for_trusted_payee(connection, order, Some(complete(listed)), NOW).unwrap()
    };
    let old = entry("1", "Garage");
    let to_the_same = again(first, &rename(old.clone(), "Miete"), std::slice::from_ref(&old));
    for order in [again(first, &add("Miete"), &[]), to_the_same] {
        assert!(db.open_trusted_payee_order(&order).is_some());
        assert_eq!(db.add_payment_order(order, NOW), Err(PaymentOrderError::SameOrderOpen));
    }
    assert!(db.has_open_trusted_payee_order(first) && !db.has_open_trusted_payee_order(second));

    // One being sent, too: nobody knows yet.
    let (mut sending, login, _) = database();
    sending.add_payment_order(again(login, &add("Miete"), &[]), NOW).unwrap();
    assert!(sending.has_open_trusted_payee_order(login));
    assert_eq!(sending.add_payment_order(again(login, &add("Miete"), &[]), NOW), Err(PaymentOrderError::SameOrderOpen));

    for order in [again(first, &add("Wohnung"), &[]), again(second, &add("Miete"), &[])] {
        assert!(db.open_trusted_payee_order(&order).is_none());
        db.add_payment_order(order, NOW).unwrap();
    }

    let open = db.payment_orders().last().unwrap().id();
    db.resolve_unknown_payment(open, false, NOW).unwrap();
    assert!(db.add_payment_order(again(first, &add("Miete"), &[]), NOW).is_ok(), "the user checked");
}

/// What a later list must say to settle each kind of order, and what settles
/// nothing.
#[test]
fn a_later_list_settles_only_what_it_shows() {
    let (old, other) = (entry("1", "Miete"), entry("9", "Garage"));
    let moved = TrustedPayee { iban: Some(OTHER_IBAN.into()), ..old.clone() };
    let change = rename(old.clone(), "Wohnung");
    let remove = TrustedPayeeOrder::Remove(old.clone());
    let new = || entry("2", "Wohnung");
    for (order, before, after, all, settles) in [
        (add("Wohnung"), vec![], vec![new()], true, true),
        (add("Wohnung"), vec![], vec![other.clone(), new()], false, true),
        (add("Wohnung"), vec![], vec![], true, false),
        (add("Wohnung"), vec![], vec![other.clone()], true, false),
        (change.clone(), vec![old.clone()], vec![new()], true, true),
        (change.clone(), vec![old.clone()], vec![entry("1", "Wohnung")], true, true),
        (change.clone(), vec![old.clone()], vec![new()], false, false),
        (change.clone(), vec![old.clone()], vec![old.clone()], true, false),
        (change.clone(), vec![old.clone()], vec![old.clone(), new()], true, false),
        (change, vec![old.clone()], vec![], true, false),
        (remove.clone(), vec![old.clone()], vec![], true, true),
        (remove.clone(), vec![old.clone()], vec![moved.clone()], true, true),
        (remove.clone(), vec![old.clone()], vec![], false, false),
        (remove.clone(), vec![old.clone()], vec![old.clone()], true, false),
        // Under another id and name: the same account.
        (remove.clone(), vec![old.clone()], vec![new()], true, false),
        (remove, vec![old.clone()], vec![bare("1")], true, false),
    ] {
        let (mut db, first, second) = database();
        let id = given(&mut db, first, &order, complete(&before), PaymentOrderState::Unknown);
        let after = TrustedPayeeList { entries: &after, complete: all };
        assert!(!db.confirm_trusted_payees(second, after, NOW), "another login's list");
        assert_eq!(db.confirm_trusted_payees(first, after, NOW), settles, "{order:?} {all}");
        let expected = if settles { PaymentOrderState::Accepted } else { PaymentOrderState::Unknown };
        assert_eq!(*db.payment_order(id).unwrap().state(), expected);
    }
}

#[test]
fn an_entry_that_may_have_been_there_before_settles_nothing() {
    let (mut db, first, _) = database();
    let cut_short = TrustedPayeeList { entries: &[], complete: false };
    given(&mut db, first, &add("Miete"), cut_short, PaymentOrderState::Unknown);
    assert!(!db.confirm_trusted_payees(first, complete(&[entry("1", "Miete")]), NOW));

    let (mut db, first, _) = database();
    let old = [entry("1", "Garage")];
    let cut_short = TrustedPayeeList { entries: &old, complete: false };
    given(&mut db, first, &rename(old[0].clone(), "Miete"), cut_short, PaymentOrderState::Unknown);
    assert!(!db.confirm_trusted_payees(first, complete(&[entry("2", "Miete")]), NOW));
}

/// It may have been the other order.
#[test]
fn two_orders_that_come_to_the_same_arent_settled_by_one_entry() {
    let (mut db, first, _) = database();
    let unknown = given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Unknown);
    let resolved = PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None };
    db.resolve_unknown_payment(unknown, false, NOW).unwrap();
    given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Accepted);
    let list = [entry("1", "Miete")];
    given(&mut db, first, &TrustedPayeeOrder::Remove(list[0].clone()), complete(&list), PaymentOrderState::Accepted);
    given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Unknown);
    assert!(!db.confirm_trusted_payees(first, complete(&list), NOW));

    let (mut db, first, _) = database();
    given(&mut db, first, &add("Miete"), complete(&[]), resolved);
    given(&mut db, first, &add("Miete"), complete(&[]), PaymentOrderState::Unknown);
    assert!(db.confirm_trusted_payees(first, complete(&list), NOW), "one not sent doesn't count");
}

#[test]
fn only_what_the_bank_reported_is_offered() {
    let (mut db, first, second) = database();
    let removal = OtherOrderKind::TrustedPayeeRemoval;
    assert!(!db.lists_trusted_payees(first) && !db.takes_trusted_payee_order(first, removal));
    let mut services = MoreServices::default();
    services.set(BankService::TrustedPayeeRemoval, Availability::Offered, true);
    db.bank_connections[0].services = Some(services);
    assert!(!db.takes_trusted_payee_order(first, removal), "without the list there is no entry to name");
    services.set(BankService::TrustedPayeeList, Availability::BankDecides, false);
    db.bank_connections[0].services = Some(services);
    assert!(db.lists_trusted_payees(first) && db.takes_trusted_payee_order(first, removal));
    for other in [OtherOrderKind::TrustedPayeeAddition, OtherOrderKind::TrustedPayeeChange] {
        assert!(!db.takes_trusted_payee_order(first, other));
    }
    assert!(!db.lists_trusted_payees(second));
}
