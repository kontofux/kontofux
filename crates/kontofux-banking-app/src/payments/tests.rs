/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::{
    generate_end_to_end_reference, offline_demo, AccountType, BackendId, BankAccount, ConnectionKind, Currency, Date,
    ExemptionChange, ExemptionDetails, ExemptionList, FinTsPinTan, HeldPayment, HeldStandingOrder, HeldTransfer,
    LinkDecision, Money, NotSentReason, PayeeVerification, PaymentDraft, PaymentRules, StandingOrderPeriod,
    StandingOrderSchedule, StandingOrderSuspension, TrustedPayee, TrustedPayeeDetails, TrustedPayeeList,
    TrustedPayeeOrder,
};

use super::*;
use kontofux_banking::{BankError, BankErrorKind, InstantStatus, OrderKind, OrderResult, OrderSummary, Validate};
use kontofux_core::extras::keys;

const NOW: Timestamp = Timestamp(1_794_830_400);
const TODAY: Date = Date::new(2026, 11, 16).unwrap();

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A database with a linked account (1) and an unlinked one (2).
fn database() -> Database {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("7".into()));
    let linked = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    db.add_account("Cash", "Wallet".into(), AccountType::Cash, eur(0));
    let remote = BankAccount {
        backend_ref: Some("11".into()),
        iban: Some("DE89370400440532013000".into()),
        currency: Some(Currency::EUR),
        ..BankAccount::default()
    };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(linked))]).unwrap();
    db
}

fn validated(kind: PaymentOrderKind) -> PaymentOrder {
    validated_for(1, kind)
}

fn validated_for(account_id: u64, kind: PaymentOrderKind) -> PaymentOrder {
    let draft = PaymentDraft {
        account_id,
        kind,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(12_345),
        purpose: "Rechnung 4711".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: TODAY, instant_transfers: true, dated_transfers: true };
    PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, NOW).unwrap()
}

fn schedule() -> StandingOrderSchedule {
    StandingOrderSchedule {
        period: StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: 1,
        first_execution: Some(Date::new(2026, 12, 1).unwrap()),
        last_execution: None,
    }
}

fn held_payment() -> HeldPayment {
    HeldPayment {
        payee_name: "Hausverwaltung".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(75_000),
        purpose: "Miete".into(),
        end_to_end_reference: None,
    }
}

fn held_standing_order() -> HeldStandingOrder {
    HeldStandingOrder { backend_ref: "STO-9".into(), payment: held_payment(), schedule: schedule() }
}

fn held_transfer() -> HeldTransfer {
    HeldTransfer {
        backend_ref: "CSE-9".into(),
        payment: held_payment(),
        execution_date: Date::new(2026, 12, 1).unwrap(),
    }
}

/// The end-to-end reference a backend sends for `order`: none where the
/// bank listed a held order without one.
fn sent_end_to_end_reference(order: &PaymentOrder) -> Option<String> {
    Some(order.end_to_end_reference())
        .filter(|reference| !reference.is_empty() && *reference != kontofux_core::sepa::NOT_PROVIDED)
        .map(Into::into)
}

/// The prepared order a backend writes for `request`, converting nothing.
fn prepared_for(request: &OrderRequest, order: &PaymentOrder) -> PreparedOrder {
    PreparedOrder {
        summary: OrderSummary {
            kind: request.kind(),
            account_iban: Some("DE89370400440532013000".into()),
            ordering_name: "Max Mustermann".into(),
            payee_name: order.payee_name().into(),
            payee_iban: order.payee_iban().into(),
            payee_bic: order.payee_bic().map(Into::into),
            amount: order.amount(),
            purpose: order.purpose().into(),
            end_to_end_reference: sent_end_to_end_reference(order),
            price: None,
        },
        conversions: vec![],
        recipe: vec![1, 2, 3],
    }
}

#[test]
fn only_linked_accounts_have_a_target() {
    let db = database();
    let target = target(&db, 1).unwrap();
    assert_eq!(target.account.backend_ref.as_deref(), Some("11"));
    assert_eq!(target.connection.backend_ref.as_deref(), Some("7"));
    assert_eq!(super::target(&db, 2), Err(TargetError::NotLinked));
    assert_eq!(super::target(&db, 9), Err(TargetError::UnknownAccount));
}

#[test]
fn a_transfer_maps_field_by_field_and_validates() {
    let mut db = database();
    let mut order = validated(PaymentOrderKind::Transfer);
    let Request::PrepareOrder { order: request, .. } = prepare_request(&mut db, &mut order).unwrap() else {
        panic!("a transfer is prepared")
    };
    let OrderRequest::Transfer(payment) = &request else { panic!("{request:?}") };
    assert_ne!(order.id(), 0, "the order's id is reserved");
    assert_eq!(payment.order_ref, order.id());
    assert_eq!(payment.kind, PaymentKind::Standard);
    assert_eq!(payment.payee_name, order.payee_name());
    assert_eq!(payment.payee_iban, order.payee_iban());
    assert_eq!(payment.amount, eur(12_345));
    assert_eq!(payment.purpose, order.purpose());
    assert_eq!(payment.end_to_end_reference, order.end_to_end_reference());
    assert_eq!(payment.account.backend_ref.as_deref(), Some("11"));
    request.validate().unwrap();
    let target = target(&db, 1).unwrap();
    let instant = order_request(&validated(PaymentOrderKind::InstantTransfer), &target).unwrap();
    assert!(matches!(instant, OrderRequest::Transfer(PaymentRequest { kind: PaymentKind::Instant, .. })));
}

#[test]
fn a_dated_transfer_is_scheduled_for_its_date() {
    let draft = PaymentDraft {
        account_id: 1,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(100),
        purpose: "Miete".into(),
        end_to_end_reference: None,
        requested_execution_date: Some(Date::new(2026, 12, 1).unwrap()),
    };
    let rules = PaymentRules { today: TODAY, instant_transfers: true, dated_transfers: true };
    let order = PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, NOW).unwrap();
    let request = order_request(&order, &target(&database(), 1).unwrap()).unwrap();
    let OrderRequest::Transfer(payment) = request else { panic!("{request:?}") };
    assert_eq!(payment.kind, PaymentKind::Scheduled(Date::new(2026, 12, 1).unwrap()));
}

#[test]
fn standing_orders_and_actions_on_held_orders_are_prepared_like_transfers() {
    let mut db = database();
    let target = target(&db, 1).unwrap();
    let mut new = validated(PaymentOrderKind::StandingOrder(schedule()));
    let Request::PrepareOrder { order: OrderRequest::StandingOrder(created), .. } =
        prepare_request(&mut db, &mut new).unwrap()
    else {
        panic!("a standing order is prepared")
    };
    assert_eq!((created.order_ref, created.schedule.clone()), (new.id(), schedule()));
    assert_eq!(created.end_to_end_reference, new.end_to_end_reference());

    let from = Date::new(2026, 12, 1);
    let change = validated(PaymentOrderKind::StandingOrderChange {
        held: held_standing_order(),
        schedule: schedule(),
        effective: from,
    });
    let OrderRequest::ChangeStandingOrder { held, order, effective } = order_request(&change, &target).unwrap() else {
        panic!()
    };
    assert_eq!((held.backend_ref.as_str(), order.amount), ("STO-9", eur(12_345)), "the new amount, the held order");
    assert_eq!(effective, from, "from the day the user chose");

    let now_and_then = |kind| PaymentOrder::for_held_order(1, kind, TODAY, NOW).unwrap();
    let suspension = StandingOrderSuspension::Executions(3);
    let suspend = now_and_then(PaymentOrderKind::StandingOrderSuspension { held: held_standing_order(), suspension });
    assert!(matches!(
        order_request(&suspend, &target).unwrap(),
        OrderRequest::SuspendStandingOrder { suspension: StandingOrderSuspension::Executions(3), .. }
    ));
    let delete = now_and_then(PaymentOrderKind::StandingOrderDeletion { held: held_standing_order(), effective: from });
    let OrderRequest::DeleteStandingOrder { held, account, effective, .. } = order_request(&delete, &target).unwrap()
    else {
        panic!()
    };
    assert_eq!((held.backend_ref.as_str(), account.backend_ref.as_deref()), ("STO-9", Some("11")));
    assert_eq!(effective, from);

    let rules = PaymentRules { today: TODAY, instant_transfers: false, dated_transfers: true };
    let draft = PaymentDraft {
        account_id: 1,
        kind: PaymentOrderKind::ScheduledTransferChange { held: held_transfer() },
        payee_name: "Hausverwaltung".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(80_000),
        purpose: "Miete".into(),
        end_to_end_reference: None,
        requested_execution_date: Some(Date::new(2026, 12, 3).unwrap()),
    };
    let later = PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, NOW).unwrap();
    let OrderRequest::ChangeScheduled { order, .. } = order_request(&later, &target).unwrap() else { panic!() };
    assert_eq!(order.kind, PaymentKind::Scheduled(Date::new(2026, 12, 3).unwrap()));
    let gone = now_and_then(PaymentOrderKind::ScheduledTransferDeletion { held: held_transfer() });
    assert!(matches!(order_request(&gone, &target).unwrap(), OrderRequest::DeleteScheduled { .. }));

    for order in [new, change, suspend, delete, later, gone] {
        order_request(&order, &target).unwrap().validate().unwrap();
    }
}

#[test]
fn a_deletion_is_stored_first_and_sent_as_reviewed() {
    let mut db = database();
    let mut order = PaymentOrder::for_held_order(
        1,
        PaymentOrderKind::StandingOrderDeletion { held: held_standing_order(), effective: None },
        TODAY,
        NOW,
    )
    .unwrap();
    let Request::PrepareOrder { order: request, .. } = prepare_request(&mut db, &mut order).unwrap() else { panic!() };
    let prepared = prepared_for(&request, &order);
    assert_eq!(check_prepared(&db, &order, &prepared), Ok(()));
    let (id, sending) = begin_sending(&mut db, order, prepared.clone(), NOW).unwrap();
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending);
    assert!(matches!(sending, Request::SubmitOrder { order: OrderRequest::DeleteStandingOrder { .. }, .. }));
    let recorded = finish_sending(&mut db, id, result(id, PaymentOutcome::Accepted), NOW).unwrap();
    assert_eq!(recorded.state, PaymentOrderState::Accepted);
}

/// A validated transfer with its id reserved, and the backend's prepared
/// order of it.
fn reviewed(db: &mut Database) -> (PaymentOrder, PreparedOrder) {
    let mut order = validated(PaymentOrderKind::Transfer);
    prepare_request(db, &mut order).unwrap();
    let prepared = PreparedOrder {
        summary: OrderSummary {
            kind: OrderKind::Transfer(PaymentKind::Standard),
            account_iban: Some("DE89370400440532013000".into()),
            ordering_name: "Max Mustermann".into(),
            payee_name: order.payee_name().into(),
            payee_iban: order.payee_iban().into(),
            payee_bic: order.payee_bic().map(Into::into),
            amount: order.amount(),
            purpose: order.purpose().into(),
            end_to_end_reference: sent_end_to_end_reference(&order),
            price: None,
        },
        conversions: vec![],
        recipe: vec![1, 2, 3],
    };
    (order, prepared)
}

#[test]
fn sending_stores_the_order_first_and_only_once() {
    let mut db = database();
    let (order, prepared) = reviewed(&mut db);
    assert_eq!(check_prepared(&db, &order, &prepared), Ok(()));
    let (id, request) = begin_sending(&mut db, order.clone(), prepared.clone(), NOW).unwrap();
    assert_eq!(id, order.id(), "under the id the backend knows");
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending);
    let Request::SubmitOrder { order: OrderRequest::Transfer(payment), prepared: sent, .. } = request else {
        panic!("{request:?}")
    };
    assert_eq!(payment.order_ref, id);
    assert_eq!((payment.payee_iban.as_str(), payment.amount), (order.payee_iban(), order.amount()));
    assert_eq!(sent, prepared, "the prepared order the user reviewed");

    // The stored order can't be sent again.
    let stored = db.payment_order(id).unwrap().clone();
    assert_eq!(
        begin_sending(&mut db, stored, prepared.clone(), NOW),
        Err(BeginError::Order(PaymentOrderError::NotValidated))
    );
    assert_eq!(
        begin_sending(&mut db, order, prepared.clone(), NOW),
        Err(BeginError::Order(PaymentOrderError::IdTaken))
    );
    let unlinked = validated_for(2, PaymentOrderKind::Transfer);
    assert_eq!(begin_sending(&mut db, unlinked, prepared, NOW), Err(BeginError::Target(TargetError::NotLinked)));
    assert_eq!(db.payment_orders().count(), 1);
}

#[test]
fn a_transfer_is_only_sent_as_the_prepared_order_that_describes_it() {
    let mut db = database();
    let (order, prepared) = reviewed(&mut db);
    let other =
        PreparedOrder { summary: OrderSummary { amount: eur(1), ..prepared.summary.clone() }, ..prepared.clone() };
    assert_eq!(check_prepared(&db, &order, &other), Err(BeginError::NotReviewed("the amount")));
    assert_eq!(begin_sending(&mut db, order.clone(), other, NOW), Err(BeginError::NotReviewed("the amount")));
    let standing = PreparedOrder {
        summary: OrderSummary { kind: OrderKind::StandingOrder(schedule()), ..prepared.summary.clone() },
        ..prepared.clone()
    };
    assert!(matches!(begin_sending(&mut db, order, standing, NOW), Err(BeginError::NotReviewed(_))));
    // Without an id reserved, nothing the backend recorded could name it.
    let unreserved = validated(PaymentOrderKind::Transfer);
    assert!(matches!(begin_sending(&mut db, unreserved, prepared, NOW), Err(BeginError::NotReviewed(_))));
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");
}

fn result(id: u64, outcome: PaymentOutcome) -> Delivery {
    Delivery::Answered(Response::Order(OrderResult {
        order_ref: id,
        outcome,
        payee_verification: Some(PayeeVerification::Match),
        payee_warning_accepted: false,
        instant_status: None,
        extras: kontofux_core::BankExtras::default(),
    }))
}

fn sent(db: &mut Database) -> u64 {
    let (order, prepared) = reviewed(db);
    begin_sending(db, order, prepared, NOW).unwrap().0
}

#[test]
fn the_backends_answer_decides_the_state() {
    for (outcome, state) in [
        (PaymentOutcome::Accepted, PaymentOrderState::Accepted),
        (
            PaymentOutcome::Rejected { reason: Some("9210".into()), over_tan: false },
            PaymentOrderState::Rejected { reason: Some("9210".into()) },
        ),
        (PaymentOutcome::Cancelled, PaymentOrderState::Cancelled),
        (
            PaymentOutcome::NotSent(
                BankError::new(BankErrorKind::BadCredentials, "9942").with_bank_message("PIN falsch"),
            ),
            PaymentOrderState::NotSent {
                reason: NotSentReason::BadCredentials,
                bank_message: Some("PIN falsch".into()),
            },
        ),
        (
            PaymentOutcome::NotSent(BankError::new(BankErrorKind::Network, "unreachable")),
            PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None },
        ),
        (
            PaymentOutcome::NotSent(BankError::new(BankErrorKind::Stale, "parameters changed")),
            PaymentOrderState::NotSent { reason: NotSentReason::Stale, bank_message: None },
        ),
        (PaymentOutcome::Unknown, PaymentOrderState::Unknown),
    ] {
        let mut db = database();
        let id = sent(&mut db);
        let recorded = finish_sending(&mut db, id, result(id, outcome), NOW).unwrap();
        assert_eq!(recorded.state, state);
        let order = db.payment_order(id).unwrap();
        assert_eq!(*order.state(), state);
        assert_eq!(order.payee_verification(), Some(&PayeeVerification::Match));
    }
}

#[test]
fn anything_but_a_fitting_answer_leaves_the_outcome_unknown() {
    for delivery in [
        Delivery::Failed,
        result(999, PaymentOutcome::Accepted),
        Delivery::Answered(Response::StandingOrders(kontofux_banking::HeldListing::all(vec![]))),
    ] {
        let mut db = database();
        let id = sent(&mut db);
        assert_eq!(
            finish_sending(&mut db, id, delivery.clone(), NOW).unwrap().state,
            PaymentOrderState::Unknown,
            "{delivery:?}"
        );
    }
}

#[test]
fn an_answer_lost_after_the_backend_recorded_the_acceptance_is_accepted() {
    // The helper died after the bank accepted the order and the state
    // came back (with the login report), but before the response.
    let mut db = database();
    let id = sent(&mut db);
    let connection = target(&db, 1).unwrap().connection_id;
    let accepted = kontofux_core::TrackedOrder {
        entry: "1".into(),
        order_ref: Some(id),
        status: kontofux_core::TrackedStatus::Accepted,
        recorded_at: NOW,
    };
    crate::orders::apply_report(&mut db, connection, vec![accepted], Some(id), NOW);

    let recorded = finish_sending(&mut db, id, Delivery::Failed, NOW).unwrap();

    assert_eq!(recorded.state, PaymentOrderState::Accepted);
    assert_eq!(crate::orders::settled_orders(&db, &BackendId::new("fake").unwrap(), "7"), ["1"]);
}

#[test]
fn a_request_that_never_started_was_not_sent() {
    let mut db = database();
    let id = sent(&mut db);
    assert_eq!(
        finish_sending(&mut db, id, Delivery::NotStarted, NOW).unwrap().state,
        PaymentOrderState::NotSent { reason: NotSentReason::NotStarted, bank_message: None }
    );
}

#[test]
fn every_error_kind_has_a_not_sent_reason() {
    assert_eq!(not_sent_reason(BankErrorKind::AccessBlocked), NotSentReason::AccessBlocked);
    assert_eq!(not_sent_reason(BankErrorKind::InvalidRequest), NotSentReason::Refused);
    assert_eq!(not_sent_reason(BankErrorKind::Busy), NotSentReason::NotStarted);
    assert_eq!(not_sent_reason(BankErrorKind::Protocol), NotSentReason::Other);
    assert_eq!(not_sent_reason(BankErrorKind::OrdersUnsettled), NotSentReason::OrdersUnsettled);
}

#[test]
fn a_standing_order_records_the_outcome_and_the_payee_decision() {
    let mut db = database();
    let mut order = validated(PaymentOrderKind::StandingOrder(schedule()));
    let Request::PrepareOrder { order: request, .. } = prepare_request(&mut db, &mut order).unwrap() else { panic!() };
    let prepared = prepared_for(&request, &order);
    let (id, _) = begin_sending(&mut db, order, prepared, NOW).unwrap();
    let mut said = BankExtras::builder();
    said.text(keys::ORDER_ID, "4711");
    let delivery = Delivery::Answered(Response::Order(OrderResult {
        order_ref: id,
        outcome: PaymentOutcome::Accepted,
        payee_verification: Some(PayeeVerification::NoMatch),
        payee_warning_accepted: true,
        instant_status: None,
        extras: said.build(),
    }));
    finish_sending(&mut db, id, delivery, NOW).unwrap();
    let order = db.payment_order(id).unwrap();
    assert_eq!(*order.state(), PaymentOrderState::Accepted);
    assert!(order.payee_warning_accepted());
    assert_eq!(order.extras().text(keys::ORDER_ID), Some("4711"));
}

#[test]
fn a_failed_instant_transfer_is_recorded_as_such() {
    let mut db = database();
    let id = sent(&mut db);
    let Delivery::Answered(Response::Order(mut answer)) = result(id, PaymentOutcome::Accepted) else { unreachable!() };
    answer.instant_status = Some(InstantStatus::Failed);

    let recorded = finish_sending(&mut db, id, Delivery::Answered(Response::Order(answer)), NOW).unwrap();

    assert_eq!(recorded.instant_status, Some(InstantStatus::Failed));
    assert_eq!(db.payment_order(id).unwrap().instant_status(), Some(InstantStatus::Failed));
}

#[test]
fn an_outcome_is_recorded_once() {
    let mut db = database();
    let id = sent(&mut db);
    finish_sending(&mut db, id, Delivery::Failed, NOW).unwrap();
    assert!(finish_sending(&mut db, id, result(id, PaymentOutcome::Accepted), NOW).is_err());
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Unknown);
}

/// Sent as what it is, and only to an own account of the login whose bank
/// offers it.
#[test]
fn an_internal_transfer_is_never_sent_as_another_one_or_to_anyone_else() {
    use kontofux_core::{AccountServices, Availability, BankService, MoreServices};
    let mut db = database();
    let connection = db.bank_connections[0].id;
    let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
    let remote = |backend_ref: &str, iban: &str| BankAccount {
        backend_ref: Some(backend_ref.into()),
        iban: Some(iban.into()),
        currency: Some(Currency::EUR),
        ..BankAccount::default()
    };
    let links = [
        (remote("11", "DE89370400440532013000"), LinkDecision::Link(1)),
        (remote("12", "DE02120300000000202051"), LinkDecision::Link(savings)),
    ];
    db.link_bank_accounts(connection, &links).unwrap();
    let offer = |db: &mut Database, internal| {
        let mut more = MoreServices::default();
        more.set(BankService::InternalTransfer, internal, false);
        let transfers = Availability::Offered;
        let services = AccountServices { transfers, more, ..kontofux_core::test_support::no_bank_services() };
        db.account_links.iter_mut().for_each(|link| link.services = Some(services));
    };
    let mut order = validated(PaymentOrderKind::InternalTransfer);
    offer(&mut db, Availability::NotOffered);
    assert_eq!(prepare_request(&mut db, &mut order), Err(BeginError::NotInternal));
    assert_eq!(order.id(), 0, "nothing reserved");

    offer(&mut db, Availability::Offered);
    let Ok(Request::PrepareOrder { order: OrderRequest::Transfer(payment), .. }) = prepare_request(&mut db, &mut order)
    else {
        panic!("a transfer")
    };
    assert_eq!((payment.kind, &payment.payee_bic), (PaymentKind::Internal, &None), "the bank has its own");
    let prepared = prepared_for(&OrderRequest::Transfer(payment), &order);
    let mut standard = prepared.clone();
    standard.summary.kind = OrderKind::Transfer(PaymentKind::Standard);
    let refused = begin_sending(&mut db, order.clone(), standard, NOW);
    assert!(matches!(refused, Err(BeginError::NotReviewed(_))), "{refused:?}");
    // The bank stopped offering it, or the account left it, since the review.
    offer(&mut db, Availability::NotOffered);
    assert_eq!(begin_sending(&mut db, order.clone(), prepared.clone(), NOW), Err(BeginError::NotInternal));
    offer(&mut db, Availability::Offered);
    let elsewhere = db.add_bank_connection(
        "Other".into(),
        db.bank_connections[0].kind.clone(),
        BackendId::new("fake").unwrap(),
        None,
    );
    let links = db.account_links.clone();
    db.account_links.iter_mut().find(|link| link.account_id == savings).unwrap().connection_id = elsewhere;
    assert_eq!(begin_sending(&mut db, order.clone(), prepared.clone(), NOW), Err(BeginError::NotInternal), "moved");
    db.account_links.retain(|link| link.account_id != savings);
    assert_eq!(begin_sending(&mut db, order.clone(), prepared.clone(), NOW), Err(BeginError::NotInternal), "unlinked");
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");

    db.account_links = links;
    let (_, request) = begin_sending(&mut db, order, prepared, NOW).unwrap();
    let Request::SubmitOrder { order: OrderRequest::Transfer(payment), .. } = request else { panic!("a transfer") };
    assert_eq!(payment.kind, PaymentKind::Internal);
}

/// Orders of the kinds this version doesn't send yet never leave as
/// something else, e.g. as a transfer: neither prepared nor stored.
#[test]
fn an_order_of_a_kind_not_sent_yet_is_refused() {
    let mut db = database();
    let connection = db.bank_connections[0].id;
    let (_, prepared) = reviewed(&mut db);
    offer_returns(&mut db, kontofux_core::Availability::Offered);
    for kind in kontofux_core::test_support::unsent_order_kinds(connection) {
        let mut order = validated(PaymentOrderKind::Transfer).with_kind_for_tests(kind.clone(), 1);
        assert_eq!(prepare_request(&mut db, &mut order), Err(BeginError::Unsupported), "{kind:?}");
        assert_eq!(check_prepared(&db, &order, &prepared), Err(BeginError::Unsupported), "{kind:?}");
        assert_eq!(begin_sending(&mut db, order, prepared.clone(), NOW), Err(BeginError::Unsupported), "{kind:?}");
    }
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");
}

/// An order for a login goes through its connection, also without an
/// account; the bank account is named only if it is one of that login.
#[test]
fn an_order_for_a_login_goes_through_its_connection() {
    let mut db = database();
    let connection = db.bank_connections[0].id;
    let through = |connection_id, account_id| {
        let kind = kontofux_core::test_support::unsent_order_kinds(connection_id).pop().unwrap();
        validated(PaymentOrderKind::Transfer).with_kind_for_tests(kind, account_id)
    };
    let target = order_target(&db, &through(connection, 0)).unwrap();
    assert_eq!((target.connection_id, &target.account), (connection, &AccountRef::default()));
    assert_eq!(target.connection.backend_ref.as_deref(), Some("7"));
    assert_eq!(order_target(&db, &through(connection, 1)).unwrap(), super::target(&db, 1).unwrap());
    assert_eq!(order_target(&db, &through(connection, 2)).unwrap().account, AccountRef::default());

    let second = db.bank_connections[0].clone();
    let other = db.add_bank_connection("Other".into(), second.kind, second.backend, None);
    let elsewhere = order_target(&db, &through(other, 1)).unwrap();
    assert_eq!((elsewhere.connection_id, elsewhere.account), (other, AccountRef::default()));
    assert_eq!(order_target(&db, &through(other + 1, 1)), Err(TargetError::NotLinked));
    let transfer = validated(PaymentOrderKind::Transfer);
    assert_eq!(order_target(&db, &transfer), super::target(&db, 1));

    // Its connection was removed: not through its account's instead.
    let mut kind = kontofux_core::test_support::unsent_order_kinds(connection).pop().unwrap();
    let PaymentOrderKind::Other(order) = &mut kind else { panic!("{kind:?}") };
    order.connection_id = None;
    let orphan = validated(PaymentOrderKind::Transfer).with_kind_for_tests(kind, 1);
    assert_eq!(order_target(&db, &orphan), Err(TargetError::NotLinked));
}

// -- Returning a direct debit ------------------------------------------------

/// The bank says whether it takes returns of the first account's debits.
fn offer_returns(db: &mut Database, availability: kontofux_core::Availability) {
    use kontofux_core::{AccountServices, BankService, MoreServices};
    let mut more = MoreServices::default();
    more.set(BankService::ReturnableDebits, kontofux_core::Availability::Offered, false);
    more.set(BankService::DirectDebitReturn, availability, false);
    let services = AccountServices { more, ..kontofux_core::test_support::no_bank_services() };
    db.account_links.iter_mut().for_each(|link| link.services = Some(services));
}

fn listed_debit(id: &str) -> kontofux_core::ReturnableDebit {
    kontofux_core::ReturnableDebit {
        payment: HeldPayment { end_to_end_reference: None, ..held_payment() },
        details: kontofux_core::DebitDetails {
            booked_on: Date::new(2026, 11, 10).unwrap(),
            booked_time: None,
            bank_id: Some(id.into()),
            transaction_code: Some("NDDT+105".into()),
            mandate_reference: Some(format!("MANDAT-{id}")),
            creditor_id: Some("DE98ZZZ09999999999".into()),
            value_date: Date::new(2026, 11, 11),
        },
        returned: false,
        returned_on: None,
    }
}

fn return_order(id: &str) -> PaymentOrder {
    PaymentOrder::for_returned_debit(1, &listed_debit(id), kontofux_core::ReturnReason::Disputed, None, NOW).unwrap()
}

/// Reviews and sends the return of the debit `id`; its order's id.
fn sent_return(db: &mut Database, id: &str) -> Result<(u64, Request), BeginError> {
    let mut order = return_order(id);
    let Request::PrepareOrder { order: request, .. } = prepare_request(db, &mut order)? else { panic!("prepared") };
    let prepared = prepared_for(&request, &order);
    begin_sending(db, order, prepared, NOW)
}

#[test]
fn a_return_names_the_debit_as_listed_and_is_stored_first() {
    let mut db = database();
    offer_returns(&mut db, kontofux_core::Availability::Offered);
    let (id, request) = sent_return(&mut db, "1").unwrap();
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending);
    let Request::SubmitOrder { order, .. } = &request else { panic!("{request:?}") };
    let OrderRequest::ReturnDebit { order_ref, payment, details, reason, .. } = order else { panic!("{order:?}") };
    let debit = listed_debit("1");
    assert_eq!((*order_ref, payment, details), (id, &debit.payment, &debit.details));
    assert_eq!(*reason, kontofux_core::ReturnReason::Disputed);
    kontofux_banking::Validate::validate(order).unwrap();
}

/// Only where the bank says that it takes them: also not after the review,
/// if it stopped meanwhile.
#[test]
fn a_return_isnt_sent_where_the_bank_doesnt_offer_it() {
    let mut db = database();
    let mut order = return_order("1");
    assert_eq!(prepare_request(&mut db, &mut order), Err(BeginError::ReturnsNotOffered), "nothing reported yet");
    offer_returns(&mut db, kontofux_core::Availability::Offered);
    let Ok(Request::PrepareOrder { order: request, .. }) = prepare_request(&mut db, &mut order) else { panic!() };
    let prepared = prepared_for(&request, &order);
    offer_returns(&mut db, kontofux_core::Availability::NotOffered);
    assert_eq!(begin_sending(&mut db, order, prepared, NOW), Err(BeginError::ReturnsNotOffered));
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");
}

/// No answer means unknown, and the same debit isn't returned again until the
/// user found out that it wasn't.
#[test]
fn a_return_without_an_answer_is_unknown_and_never_sent_again() {
    let again = Err(BeginError::Order(PaymentOrderError::AlreadyReturned));
    let mut db = database();
    offer_returns(&mut db, kontofux_core::Availability::Offered);
    let (id, _) = sent_return(&mut db, "1").unwrap();
    assert_eq!(sent_return(&mut db, "1").map(|_| ()), again, "being sent");
    let outcome = finish_sending(&mut db, id, Delivery::Failed, NOW).unwrap();
    assert_eq!(outcome.state, PaymentOrderState::Unknown);
    assert_eq!(sent_return(&mut db, "1").map(|_| ()), again);
    assert!(sent_return(&mut db, "2").is_ok(), "another debit");

    db.resolve_unknown_payment(id, false, NOW).unwrap();
    let (second, _) = sent_return(&mut db, "1").unwrap();
    finish_sending(&mut db, second, result(second, PaymentOutcome::Accepted), NOW).unwrap();
    assert_eq!(sent_return(&mut db, "1").map(|_| ()), again, "accepted");
}

/// Two reviews of the same debit are open: only one is sent.
#[test]
fn a_debit_reviewed_twice_is_returned_once() {
    let mut db = database();
    offer_returns(&mut db, kontofux_core::Availability::Offered);
    let mut reviewed = || {
        let mut order = return_order("1");
        let Ok(Request::PrepareOrder { order: request, .. }) = prepare_request(&mut db, &mut order) else { panic!() };
        let prepared = prepared_for(&request, &order);
        (order, prepared)
    };
    let (first, second) = (reviewed(), reviewed());
    begin_sending(&mut db, first.0, first.1, NOW).unwrap();
    let refused = begin_sending(&mut db, second.0, second.1, NOW).map(|_| ());
    assert_eq!(refused, Err(BeginError::Order(PaymentOrderError::AlreadyReturned)));
}

// -- The payees a login trusts -------------------------------------------------

/// The first login's bank lists its trusted payees and takes new ones and
/// changes, and `removals`.
fn offer_trusted_payees(db: &mut Database, removals: kontofux_core::Availability) {
    use kontofux_core::{Availability, BankService, MoreServices};
    let mut more = MoreServices::default();
    for service in [BankService::TrustedPayeeList, BankService::TrustedPayeeAddition, BankService::TrustedPayeeChange] {
        more.set(service, Availability::Offered, false);
    }
    more.set(BankService::TrustedPayeeRemoval, removals, false);
    db.bank_connections[0].services = Some(more);
}

fn trusted_entry(id: &str) -> TrustedPayee {
    TrustedPayee {
        id: id.into(),
        entry_name: Some(format!("Miete {id}")),
        name: Some("Max Vermieter".into()),
        iban: Some(if id == "1" { "DE02120300000000202051" } else { "DE89370400440532013000" }.into()),
        bic: None,
    }
}

fn trusted_order(db: &Database, order: &TrustedPayeeOrder) -> PaymentOrder {
    let entries = [trusted_entry("1"), trusted_entry("2")];
    let list = TrustedPayeeList { entries: &entries, complete: true };
    PaymentOrder::for_trusted_payee(db.bank_connections[0].id, order, Some(list), NOW).unwrap()
}

/// Has the order prepared and reviewed.
fn reviewed_trusted(db: &mut Database, order: &TrustedPayeeOrder) -> Result<(PaymentOrder, PreparedOrder), BeginError> {
    let mut order = trusted_order(db, order);
    let Request::PrepareOrder { order: request, .. } = prepare_request(db, &mut order)? else { panic!("prepared") };
    let mut prepared = prepared_for(&request, &order);
    (prepared.summary.account_iban, prepared.summary.ordering_name) = (None, String::new());
    check_prepared(db, &order, &prepared).unwrap();
    Ok((order, prepared))
}

fn sent_trusted(db: &mut Database, order: &TrustedPayeeOrder) -> Result<(u64, Request), BeginError> {
    let (order, prepared) = reviewed_trusted(db, order)?;
    begin_sending(db, order, prepared, NOW)
}

#[test]
fn an_order_on_a_trusted_payee_names_the_entry_as_listed_and_is_stored_first() {
    let mut db = database();
    offer_trusted_payees(&mut db, kontofux_core::Availability::Offered);
    let details = TrustedPayeeDetails {
        entry_name: "Wohnung".into(),
        name: "Max Vermieter".into(),
        iban: "DE02120300000000202051".into(),
        bic: None,
    };
    for order in [
        TrustedPayeeOrder::Add(TrustedPayeeDetails { entry_name: "Neu".into(), ..details.clone() }),
        TrustedPayeeOrder::Change { entry: trusted_entry("1"), details },
        TrustedPayeeOrder::Remove(trusted_entry("2")),
    ] {
        let (id, request) = sent_trusted(&mut db, &order).unwrap();
        assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending);
        let Request::SubmitOrder { order: sent, connection, .. } = &request else { panic!("{request:?}") };
        assert_eq!(*sent, OrderRequest::TrustedPayee { order_ref: id, order });
        assert_eq!(connection.backend_ref.as_deref(), Some("7"));
        kontofux_banking::Validate::validate(&request).unwrap();
    }
}

/// Also not after the review, if the bank stopped meanwhile; and never as
/// something else.
#[test]
fn a_trusted_payee_order_isnt_sent_where_the_bank_doesnt_offer_it() {
    use kontofux_core::Availability::{NotOffered, Offered};
    let refused = Err(BeginError::LoginOrderNotOffered);
    let removal = TrustedPayeeOrder::Remove(trusted_entry("1"));
    let mut db = database();
    assert_eq!(reviewed_trusted(&mut db, &removal).map(drop), refused, "nothing reported yet");
    offer_trusted_payees(&mut db, NotOffered);
    assert_eq!(reviewed_trusted(&mut db, &removal).map(drop), refused);
    offer_trusted_payees(&mut db, Offered);
    let (order, prepared) = reviewed_trusted(&mut db, &removal).unwrap();
    offer_trusted_payees(&mut db, NotOffered);
    assert_eq!(begin_sending(&mut db, order, prepared, NOW).map(drop), refused);
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");
}

/// No answer means unknown, and the same isn't sent again until the user
/// found out what became of it; neither are two reviews of the same.
#[test]
fn a_trusted_payee_order_without_an_answer_is_unknown_and_never_sent_again() {
    let again = Err(BeginError::Order(PaymentOrderError::SameOrderOpen));
    let removal = TrustedPayeeOrder::Remove(trusted_entry("1"));
    let mut db = database();
    offer_trusted_payees(&mut db, kontofux_core::Availability::Offered);
    let (second, second_prepared) = reviewed_trusted(&mut db, &removal).unwrap();
    let (id, _) = sent_trusted(&mut db, &removal).unwrap();
    assert_eq!(sent_trusted(&mut db, &removal).map(drop), again, "being sent");
    assert_eq!(begin_sending(&mut db, second, second_prepared, NOW).map(drop), again, "reviewed before");
    let outcome = finish_sending(&mut db, id, Delivery::Failed, NOW).unwrap();
    assert_eq!(outcome.state, PaymentOrderState::Unknown);
    assert_eq!(reviewed_trusted(&mut db, &removal).map(drop), again, "refused before the review");
    assert!(sent_trusted(&mut db, &TrustedPayeeOrder::Remove(trusted_entry("2"))).is_ok(), "another entry");

    db.resolve_unknown_payment(id, false, NOW).unwrap();
    assert!(sent_trusted(&mut db, &removal).is_ok());
}

// -- Exemption orders ----------------------------------------------------------

/// The first login's bank lists its exemption orders and takes new ones and
/// changes, and `removals`.
fn offer_exemption_orders(db: &mut Database, removals: kontofux_core::Availability) {
    use kontofux_core::{Availability, BankService, MoreServices};
    let mut more = MoreServices::default();
    for service in
        [BankService::ExemptionOrderList, BankService::ExemptionOrderCreation, BankService::ExemptionOrderChange]
    {
        more.set(service, Availability::Offered, false);
    }
    more.set(BankService::ExemptionOrderRemoval, removals, false);
    db.bank_connections[0].services = Some(more);
}

/// The order the demo bank lists for two years, and what becomes of it.
fn exemption_orders() -> [ExemptionChange; 3] {
    let held = offline_demo::exemption_orders(TODAY)[0].held().unwrap();
    let details = ExemptionDetails {
        amount: eur(7_700),
        valid_from: TODAY,
        valid_to: None,
        marital_status: held.marital_status.unwrap(),
        partner_consent: false,
    };
    [
        ExemptionChange::Create(ExemptionDetails { amount: eur(0), ..details.clone() }),
        ExemptionChange::Change { held: held.clone(), details },
        ExemptionChange::Delete { held, partner_consent: false },
    ]
}

/// Has the order prepared and reviewed.
fn reviewed_exemption(
    db: &mut Database,
    change: &ExemptionChange,
) -> Result<(PaymentOrder, PreparedOrder), BeginError> {
    let entries = offline_demo::exemption_orders(TODAY);
    let list = ExemptionList { entries: &entries, complete: true };
    let mut order = PaymentOrder::for_exemption(db.bank_connections[0].id, change, Some(list), NOW).unwrap();
    let Request::PrepareOrder { order: request, .. } = prepare_request(db, &mut order)? else { panic!("prepared") };
    let mut prepared = prepared_for(&request, &order);
    (prepared.summary.account_iban, prepared.summary.ordering_name) = (None, String::new());
    check_prepared(db, &order, &prepared).unwrap();
    Ok((order, prepared))
}

/// The order carries how many entries of the list the user saw go with it, and
/// is stored before it is sent.
#[test]
fn an_exemption_order_names_what_the_bank_listed_and_is_stored_first() {
    let mut db = database();
    offer_exemption_orders(&mut db, kontofux_core::Availability::Offered);
    for (change, times) in exemption_orders().into_iter().zip([0, 2, 2]) {
        let (order, prepared) = reviewed_exemption(&mut db, &change).unwrap();
        let (id, request) = begin_sending(&mut db, order, prepared, NOW).unwrap();
        let stored = db.payment_order(id).unwrap();
        assert_eq!(*stored.state(), PaymentOrderState::Sending);
        assert_eq!(stored.amount(), change.amount());
        let Request::SubmitOrder { order: sent, connection, .. } = &request else { panic!("{request:?}") };
        assert!(*sent == OrderRequest::Exemption { order_ref: id, order: change, listed_times: times });
        assert_eq!(connection.backend_ref.as_deref(), Some("7"));
        request.validate().unwrap();
    }
}

/// Also not after the review, if the bank stopped meanwhile.
#[test]
fn an_exemption_order_isnt_sent_where_the_bank_doesnt_offer_it() {
    use kontofux_core::Availability::{NotOffered, Offered};
    let refused = Some(BeginError::LoginOrderNotOffered);
    let [_, _, deletion] = exemption_orders();
    let mut db = database();
    assert_eq!(reviewed_exemption(&mut db, &deletion).err(), refused, "nothing reported yet");
    offer_trusted_payees(&mut db, Offered);
    assert_eq!(reviewed_exemption(&mut db, &deletion).err(), refused, "another list");
    offer_exemption_orders(&mut db, NotOffered);
    assert_eq!(reviewed_exemption(&mut db, &deletion).err(), refused);
    offer_exemption_orders(&mut db, Offered);
    let (order, prepared) = reviewed_exemption(&mut db, &deletion).unwrap();
    offer_exemption_orders(&mut db, NotOffered);
    assert_eq!(begin_sending(&mut db, order, prepared, NOW).err(), refused);
    assert_eq!(db.payment_orders().count(), 0, "nothing stored");
}

/// No answer means unknown, and nothing that comes to the same is sent until
/// the user found out what became of it.
#[test]
fn an_exemption_order_without_an_answer_is_unknown_and_never_sent_again() {
    let again = Some(BeginError::Order(PaymentOrderError::SameOrderOpen));
    let mut db = database();
    offer_exemption_orders(&mut db, kontofux_core::Availability::Offered);
    for change in exemption_orders() {
        let second = reviewed_exemption(&mut db, &change).unwrap();
        let first = reviewed_exemption(&mut db, &change).unwrap();
        let (id, _) = begin_sending(&mut db, first.0, first.1, NOW).unwrap();
        assert_eq!(begin_sending(&mut db, second.0, second.1, NOW).err(), again, "being sent");
        let outcome = finish_sending(&mut db, id, Delivery::Failed, NOW).unwrap();
        assert_eq!(outcome.state, PaymentOrderState::Unknown);
        assert_eq!(reviewed_exemption(&mut db, &change).err(), again, "refused before the review");
        db.resolve_unknown_payment(id, false, NOW).unwrap();
        assert!(reviewed_exemption(&mut db, &change).is_ok());
    }
}
