/* payments/exemption/tests.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_model::{Availability, Currency, Date, ExemptionPlace, Money, MoreServices};

use super::*;
use crate::model::PaymentOrderState;
use crate::payments::{PaymentOrderError, PaymentOutcome};
use crate::{BackendId, ConnectionKind, FinTsPinTan};

const NOW: Timestamp = Timestamp(1_794_830_400);

fn euros(euros: i64) -> Money {
    Money::from_minor(euros * 100, Currency::EUR)
}

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

/// An order of the year 2026 on, without an end.
fn listed(id: &str, amount: i64) -> ListedExemptionOrder {
    ListedExemptionOrder {
        certificate: false,
        id: Some(id.into()),
        institution: None,
        bank_code: None,
        place: ExemptionPlace::LoginBank,
        valid_from: date(2026, 1, 1),
        valid_to: None,
        amount: Some(euros(amount)),
        marital_status: Some(MaritalStatus::Single),
        used: Some(euros(12)),
        remaining: None,
        submitted: Some(date(2025, 12, 3)),
        has_unread_entry: false,
    }
}

/// As [`listed`] says it.
fn details(amount: i64) -> ExemptionDetails {
    ExemptionDetails {
        amount: euros(amount),
        valid_from: date(2026, 1, 1),
        valid_to: None,
        marital_status: MaritalStatus::Single,
        partner_consent: false,
    }
}

fn create(amount: i64) -> ExemptionChange {
    ExemptionChange::Create(details(amount))
}

fn change(entry: &ListedExemptionOrder, amount: i64) -> ExemptionChange {
    ExemptionChange::Change { held: entry.held().unwrap(), details: details(amount) }
}

fn delete(entry: &ListedExemptionOrder) -> ExemptionChange {
    ExemptionChange::Delete { held: entry.held().unwrap(), partner_consent: false }
}

fn complete(entries: &[ListedExemptionOrder]) -> ExemptionList<'_> {
    ExemptionList { entries, complete: true }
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
    change: &ExemptionChange,
    before: ExemptionList<'_>,
    state: PaymentOrderState,
) -> u64 {
    let order = PaymentOrder::for_exemption(connection, change, Some(before), NOW).unwrap();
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
fn an_order_keeps_everything_it_declares_and_names() {
    let entry = listed("1", 300);
    let elsewhere = ListedExemptionOrder {
        bank_code: Some("70022200".into()),
        place: ExemptionPlace::OtherInstitution,
        valid_to: Some(date(2026, 12, 31)),
        marital_status: None,
        submitted: None,
        ..listed("2", 0)
    };
    let joint = ExemptionDetails {
        valid_to: Some(date(2028, 12, 31)),
        marital_status: MaritalStatus::MarriedJointly,
        partner_consent: true,
        ..details(0)
    };
    let of_partners = ExemptionChange::Delete {
        held: HeldExemptionOrder { marital_status: Some(MaritalStatus::MarriedJointly), ..elsewhere.held().unwrap() },
        partner_consent: true,
    };
    let list =
        [entry.clone(), elsewhere.clone(), ListedExemptionOrder { valid_from: date(2027, 1, 1), ..entry.clone() }];
    for (change, times) in [
        (create(1), 0),
        (ExemptionChange::Create(joint.clone()), 0),
        (change(&entry, 1), 2),
        (ExemptionChange::Change { held: elsewhere.held().unwrap(), details: joint }, 1),
        (delete(&entry), 2),
        (of_partners, 1),
    ] {
        let given = PaymentOrder::for_exemption(7, &change, Some(complete(&list)), NOW).unwrap();
        assert_eq!(*given.state(), PaymentOrderState::Validated);
        assert_eq!((given.login_connection(), given.account_id()), (Some(7), 0));
        assert_eq!((given.amount(), given.exemption_listed_times()), (change.amount(), times));
        assert!(given.is_without_account() && !given.pays() && !given.is_transfer());
        assert!(given.payee_name().is_empty() && given.payee_iban().is_empty());
        assert_eq!(given.trusted_payee_order(), None);
        let bytes = postcard::to_allocvec(&given).unwrap();
        let read: PaymentOrder = postcard::from_bytes(&bytes).unwrap();
        assert!(read.exemption_change().as_ref() == Some(&change), "{change:?} as stored");
        assert_eq!(read.exemption_listed_times(), times);
        // Kept with the order: where it is held doesn't depend on a connection.
        let held_at = change.held().is_some_and(|held| held.id == "2").then_some("70022200");
        assert_eq!(read.exemption_elsewhere(), held_at);
    }
}

/// A stored order that lacks something, or doesn't fit, is none: nothing is
/// made up for it.
#[test]
fn an_incomplete_order_says_nothing() {
    let entry = listed("1", 300);
    let whole = PaymentOrder::for_exemption(7, &change(&entry, 1), Some(complete(&[entry])), NOW).unwrap();
    assert!(whole.exemption_change().is_some());
    let broken = |change: fn(&mut PaymentOrder)| {
        let mut order = whole.clone();
        change(&mut order);
        order.exemption_change()
    };
    fn other(order: &mut PaymentOrder) -> &mut OtherOrder {
        match &mut order.kind {
            PaymentOrderKind::Other(other) => other,
            kind => panic!("{kind:?}"),
        }
    }
    for change in [
        (|order| other(order).target = None) as fn(&mut PaymentOrder),
        |order| other(order).details = BankExtras::default(),
        |order| order.amount = euros(-1),
        // What it was before: a change that changes nothing.
        |order| order.amount = euros(300),
        |order| other(order).number = 250,
    ] {
        assert!(broken(change).is_none());
    }
    let mut deletion =
        PaymentOrder::for_exemption(7, &delete(&listed("1", 300)), Some(complete(&[listed("1", 300)])), NOW).unwrap();
    deletion.amount = euros(1);
    assert!(deletion.exemption_change().is_none(), "the amount shown isn't the one the bank is told");
}

#[test]
fn an_order_fits_the_list_the_user_saw() {
    let list = [listed("1", 300), listed("2", 500)];
    let refused = |change: &ExemptionChange, list: Option<&[ListedExemptionOrder]>| {
        PaymentOrder::for_exemption(7, change, list.map(complete), NOW).err()
    };
    assert_eq!(refused(&create(1), Some(&list)), None);
    assert_eq!(refused(&create(1), None), Some(LoginOrderRefusal::NoList));
    assert_eq!(refused(&create(-1), Some(&list)), Some(LoginOrderRefusal::Invalid));
    assert_eq!(refused(&create(300), Some(&list)), Some(LoginOrderRefusal::AlreadyListed));
    assert_eq!(refused(&change(&list[0], 500), Some(&list)), Some(LoginOrderRefusal::AlreadyListed));
    // The id alone doesn't make it the order the user saw.
    for gone in [listed("3", 300), listed("1", 301)] {
        assert_eq!(refused(&change(&gone, 1), Some(&list)), Some(LoginOrderRefusal::NotListed));
        assert_eq!(refused(&delete(&gone), Some(&list)), Some(LoginOrderRefusal::NotListed));
    }
    // Income was paid meanwhile: still the same order.
    let used = [ListedExemptionOrder { used: Some(euros(200)), ..listed("1", 300) }];
    assert_eq!(refused(&delete(&list[0]), Some(&used)), None);
}

#[test]
fn nothing_is_ordered_again_while_the_outcome_is_unknown() {
    let (mut db, first, second) = database();
    let list = [listed("1", 300)];
    let order = |connection, change: &ExemptionChange| {
        PaymentOrder::for_exemption(connection, change, Some(complete(&list)), NOW).unwrap()
    };
    let id = given(&mut db, first, &create(1), complete(&list), PaymentOrderState::Unknown);
    assert!(db.has_open_exemption_order(first) && !db.has_open_exemption_order(second));
    assert!(!db.has_open_trusted_payee_order(first));
    for same in [create(1), change(&list[0], 1)] {
        assert_eq!(db.add_payment_order(order(first, &same), NOW), Err(PaymentOrderError::SameOrderOpen));
    }
    for (connection, other) in [(first, create(2)), (first, delete(&list[0])), (second, create(1))] {
        assert!(db.open_login_order(&order(connection, &other)).is_none());
    }
    db.resolve_unknown_payment(id, false, NOW).unwrap();
    assert!(db.add_payment_order(order(first, &create(1)), NOW).is_ok(), "the user checked");
}

/// What a later list must say to settle each kind of order, and what settles
/// nothing.
#[test]
fn a_later_list_settles_only_what_it_shows() {
    let (old, other) = (listed("1", 300), listed("9", 50));
    let changed = || listed("1", 400);
    let renumbered = || listed("2", 300);
    let elsewhere = ListedExemptionOrder {
        bank_code: Some("70022200".into()),
        place: ExemptionPlace::OtherInstitution,
        ..listed("2", 400)
    };
    let (new, more, gone) = (create(400), change(&old, 400), delete(&old));
    for (order, before, after, all, settles) in [
        (&new, vec![], vec![changed()], true, true),
        (&new, vec![], vec![other.clone(), changed()], false, true),
        (&new, vec![], vec![], true, false),
        (&new, vec![], vec![other.clone()], true, false),
        (&new, vec![], vec![elsewhere.clone()], true, false),
        // There before: it shows nothing.
        (
            &new,
            vec![ListedExemptionOrder { place: ExemptionPlace::Unclear, ..changed() }],
            vec![changed()],
            true,
            false,
        ),
        (&more, vec![old.clone()], vec![changed()], true, true),
        (&more, vec![old.clone()], vec![listed("2", 400)], true, true),
        (&more, vec![old.clone()], vec![changed()], false, false),
        (&more, vec![old.clone()], vec![old.clone()], true, false),
        (&more, vec![old.clone()], vec![old.clone(), changed()], true, false),
        (&more, vec![old.clone()], vec![], true, false),
        (&gone, vec![old.clone()], vec![], true, true),
        (&gone, vec![old.clone()], vec![other.clone()], true, true),
        (&gone, vec![old.clone()], vec![], false, false),
        (&gone, vec![old.clone()], vec![old.clone()], true, false),
        (&gone, vec![old.clone()], vec![changed()], true, false),
        (&gone, vec![old.clone()], vec![renumbered()], true, false),
    ] {
        let (mut db, first, second) = database();
        let id = given(&mut db, first, order, complete(&before), PaymentOrderState::Unknown);
        let list = ExemptionList { entries: &after, complete: all };
        assert!(!db.confirm_exemption_orders(second, list, NOW), "another login's list");
        assert_eq!(db.confirm_exemption_orders(first, list, NOW), settles, "{order:?} {} {all}", after.len());
        let expected = if settles { PaymentOrderState::Accepted } else { PaymentOrderState::Unknown };
        assert_eq!(*db.payment_order(id).unwrap().state(), expected);
    }
}

#[test]
fn what_may_have_been_there_before_or_be_another_orders_settles_nothing() {
    let (mut db, first, _) = database();
    let cut_short = ExemptionList { entries: &[], complete: false };
    given(&mut db, first, &create(400), cut_short, PaymentOrderState::Unknown);
    let list = [listed("1", 400)];
    assert!(!db.confirm_exemption_orders(first, complete(&list), NOW));

    let (mut db, first, _) = database();
    given(&mut db, first, &create(400), complete(&[]), PaymentOrderState::Accepted);
    given(&mut db, first, &create(400), complete(&[]), PaymentOrderState::Unknown);
    assert!(!db.confirm_exemption_orders(first, complete(&list), NOW));
}

#[test]
fn only_what_the_bank_reported_is_offered() {
    let (mut db, first, second) = database();
    let removal = OtherOrderKind::ExemptionOrderRemoval;
    assert!(!db.lists_exemption_orders(first) && !db.takes_login_order(first, removal));
    let mut services = MoreServices::default();
    services.set(BankService::ExemptionOrderRemoval, Availability::Offered, true);
    services.set(BankService::TrustedPayeeList, Availability::Offered, true);
    db.bank_connections[0].services = Some(services);
    assert!(!db.takes_login_order(first, removal), "without the list there is no order to name");
    services.set(BankService::ExemptionOrderList, Availability::BankDecides, false);
    db.bank_connections[0].services = Some(services);
    assert!(db.lists_exemption_orders(first) && db.takes_login_order(first, removal));
    for other in [OtherOrderKind::ExemptionOrderCreation, OtherOrderKind::ExemptionOrderChange] {
        assert!(!db.takes_login_order(first, other));
    }
    assert!(!db.lists_exemption_orders(second));
}
