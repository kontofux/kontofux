/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::{
    generate_end_to_end_reference, AccountType, Currency, Date, DoubtReason, FinTsPinTan, Money, NotSentReason,
    PaymentDraft, PaymentOrder, PaymentOrderKind, PaymentOutcome, PaymentRules,
};

use super::*;

const NOW: Timestamp = Timestamp(1_794_830_400);
const LATER: Timestamp = Timestamp(1_794_830_460);
const IN_DOUBT: TrackedStatus = TrackedStatus::InDoubt(DoubtReason::NoAnswer);

fn backend() -> BackendId {
    BackendId::new("fake").unwrap()
}

/// A database with one connection (login "7") and its account.
fn database() -> (Database, u64) {
    let mut db = Database::default();
    let kind = kontofux_core::ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, backend(), Some("7".into()));
    db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    (db, connection)
}

/// Stores an order as `Sending`, then moves it to `state`.
fn order_in(db: &mut Database, state: &PaymentOrderState) -> u64 {
    let draft = PaymentDraft {
        account_id: 1,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(1_250, Currency::EUR),
        purpose: "Miete".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules =
        PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: true, dated_transfers: true };
    let order = PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, NOW).unwrap();
    let id = db.add_payment_order(order, NOW).unwrap();
    if *state != PaymentOrderState::Sending {
        let outcome = PaymentOutcome {
            state: state.clone(),
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: kontofux_core::BankExtras::default(),
        };
        db.record_payment_outcome(id, outcome, NOW).unwrap();
    }
    id
}

fn tracked(entry: u64, order_ref: Option<u64>, status: TrackedStatus) -> TrackedOrder {
    TrackedOrder { entry: entry.to_string(), order_ref, status, recorded_at: NOW }
}

fn state(db: &Database, id: u64) -> PaymentOrderState {
    db.payment_order(id).unwrap().state().clone()
}

fn not_sent() -> PaymentOrderState {
    PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None }
}

#[test]
fn every_row_of_the_table_has_its_decision() {
    use PaymentOrderState as S;
    let rows = [
        (TrackedStatus::Accepted, Some(S::Sending), Decision::Accept),
        (TrackedStatus::Accepted, Some(S::Unknown), Decision::Accept),
        (TrackedStatus::Accepted, Some(S::Accepted), Decision::Settle),
        (TrackedStatus::Accepted, Some(S::Rejected { reason: None }), Decision::Accept),
        (TrackedStatus::Accepted, Some(not_sent()), Decision::Accept),
        (TrackedStatus::Accepted, Some(S::Cancelled), Decision::Accept),
        (IN_DOUBT, Some(S::Sending), Decision::Doubt),
        (IN_DOUBT, Some(S::Unknown), Decision::Keep),
        (IN_DOUBT, Some(S::Accepted), Decision::Settle),
        (IN_DOUBT, Some(S::Cancelled), Decision::Settle),
        (IN_DOUBT, Some(S::Rejected { reason: None }), Decision::Settle),
        (IN_DOUBT, Some(not_sent()), Decision::Settle),
        (TrackedStatus::Accepted, Some(S::Validated), Decision::Keep),
        (IN_DOUBT, Some(S::Draft), Decision::Keep),
        (TrackedStatus::Accepted, None, Decision::Unrecognised),
        (IN_DOUBT, None, Decision::Unrecognised),
    ];
    for (status, order, expected) in rows {
        assert_eq!(decide(status, order.as_ref()), expected, "{status:?} / {order:?}");
    }
}

#[test]
fn an_order_the_bank_accepted_is_recorded_as_accepted_and_settled() {
    let (mut db, connection) = database();
    let unknown = order_in(&mut db, &PaymentOrderState::Unknown);
    let accepted = order_in(&mut db, &PaymentOrderState::Accepted);
    let report =
        vec![tracked(1, Some(unknown), TrackedStatus::Accepted), tracked(2, Some(accepted), TrackedStatus::Accepted)];

    let found = apply_report(&mut db, connection, report, None, LATER);

    assert_eq!(found.accepted, [unknown]);
    assert!(found.executed_despite.is_empty());
    assert_eq!(state(&db, unknown), PaymentOrderState::Accepted);
    assert_eq!(settled_orders(&db, &backend(), "7"), ["1", "2"]);
}

#[test]
fn an_order_recorded_as_not_executed_that_the_bank_accepted_warns_the_user() {
    let (mut db, connection) = database();
    let refused = order_in(&mut db, &not_sent());

    let found =
        apply_report(&mut db, connection, vec![tracked(1, Some(refused), TrackedStatus::Accepted)], None, LATER);

    assert_eq!((found.accepted, found.executed_despite), (vec![refused], vec![refused]));
    assert_eq!(state(&db, refused), PaymentOrderState::Accepted);
}

#[test]
fn an_order_in_doubt_stays_until_the_user_resolved_it_then_is_settled() {
    let (mut db, connection) = database();
    let sending = order_in(&mut db, &PaymentOrderState::Sending);
    let report = vec![tracked(4, Some(sending), IN_DOUBT)];

    let found = apply_report(&mut db, connection, report.clone(), None, LATER);
    assert_eq!(found.in_doubt, [sending]);
    assert_eq!(state(&db, sending), PaymentOrderState::Unknown, "never failed, never done");
    assert!(settled_orders(&db, &backend(), "7").is_empty());

    // The next report still has it: kept.
    apply_report(&mut db, connection, report.clone(), None, LATER);
    assert!(settled_orders(&db, &backend(), "7").is_empty());

    // The user checked the account.
    db.resolve_unknown_payment(sending, false, LATER).unwrap();
    reconcile_all(&mut db, LATER);
    assert_eq!(settled_orders(&db, &backend(), "7"), ["4"]);

    // The backend settled it: the report no longer has it.
    apply_report(&mut db, connection, vec![], None, LATER);
    assert!(settled_orders(&db, &backend(), "7").is_empty());
    assert!(db.bank_connection(connection).unwrap().tracked_orders.is_empty());
}

#[test]
fn the_order_a_request_sends_is_left_to_its_own_result() {
    let (mut db, connection) = database();
    let sending = order_in(&mut db, &PaymentOrderState::Sending);

    let found = apply_report(
        &mut db,
        connection,
        vec![tracked(1, Some(sending), TrackedStatus::Accepted)],
        Some(sending),
        LATER,
    );

    assert_eq!(found, Reconciled::default());
    assert_eq!(state(&db, sending), PaymentOrderState::Sending, "its result is recorded first");
    assert!(settled_orders(&db, &backend(), "7").is_empty());
    // Once recorded, the entry is settled.
    let outcome = PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: kontofux_core::BankExtras::default(),
    };
    db.record_payment_outcome(sending, outcome, LATER).unwrap();
    reconcile(&mut db, connection, None, LATER);
    assert_eq!(settled_orders(&db, &backend(), "7"), ["1"]);
}

#[test]
fn an_unrecognised_bank_order_is_kept_until_the_user_dismisses_it() {
    let (mut db, connection) = database();
    let report = vec![tracked(3, None, IN_DOUBT), tracked(5, Some(99), TrackedStatus::Accepted)];

    let found = apply_report(&mut db, connection, report, None, LATER);

    assert_eq!(found.unrecognised, 2);
    assert_eq!(open_for_the_user(&db), 2);
    assert!(settled_orders(&db, &backend(), "7").is_empty());
    assert!(dismiss(&mut db, connection, "3"));
    assert!(!dismiss(&mut db, connection, "42"), "no such entry");
    assert_eq!(settled_orders(&db, &backend(), "7"), ["3"]);
    let shown = unrecognised(&db);
    assert_eq!(
        shown.iter().map(|found| (found.order.entry.as_str(), found.dismissed)).collect::<Vec<_>>(),
        [("3", true), ("5", false)]
    );
    assert_eq!(open_for_the_user(&db), 1);
}

#[test]
fn an_app_order_can_not_be_dismissed_as_unrecognised() {
    let (mut db, connection) = database();
    let unknown = order_in(&mut db, &PaymentOrderState::Unknown);
    apply_report(&mut db, connection, vec![tracked(1, Some(unknown), IN_DOUBT)], None, LATER);

    assert!(!dismiss(&mut db, connection, "1"), "the user resolves it as the order it is");
    assert!(settled_orders(&db, &backend(), "7").is_empty());
}

#[test]
fn settled_entries_go_to_the_requests_of_their_own_login_only() {
    let (mut db, connection) = database();
    apply_report(&mut db, connection, vec![tracked(1, None, IN_DOUBT)], None, LATER);
    dismiss(&mut db, connection, "1");

    assert_eq!(settled_orders(&db, &backend(), "7"), ["1"]);
    assert!(settled_orders(&db, &backend(), "8").is_empty());
    assert!(settled_orders(&db, &BackendId::new("other").unwrap(), "7").is_empty());
}
