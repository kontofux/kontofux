/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::model::{
    AccountType, CollectivePayment, HeldStandingOrder, HeldTransfer, NotSentReason, OtherOrder, OtherOrderKind,
    ReturnedDebit, StandingOrderPeriod, StandingOrderSuspension, Transaction,
};
use kontofux_model::money::Currency;
use kontofux_model::BookingStatus;

fn d(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

const TODAY: Date = Date::new(2026, 11, 16).unwrap();
/// 2026-11-16 12:00 UTC.
const NOW: Timestamp = Timestamp(1_794_830_400);

fn rules() -> PaymentRules {
    PaymentRules { today: TODAY, instant_transfers: false, dated_transfers: false }
}

fn draft() -> PaymentDraft {
    PaymentDraft {
        account_id: 1,
        kind: PaymentOrderKind::Transfer,
        payee_name: " Erika Mustermann ".into(),
        payee_iban: "de02 1203 0000 0000 2020 51".into(),
        payee_bic: Some(" ".into()),
        amount: eur(12_345),
        purpose: "Rechnung 4711".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    }
}

fn validate(draft: &PaymentDraft, rules: PaymentRules) -> Result<PaymentOrder, Vec<PaymentProblem>> {
    PaymentOrder::validate_draft(draft, rules, || "KFXGENERATED".into(), NOW)
}

#[test]
fn a_valid_draft_becomes_a_normalized_validated_order() {
    let order = validate(&draft(), rules()).unwrap();
    assert_eq!(*order.state(), PaymentOrderState::Validated);
    assert_eq!(order.payee_name, "Erika Mustermann");
    assert_eq!(order.payee_iban, "DE02120300000000202051");
    assert_eq!(order.payee_bic, None, "an empty BIC means none");
    assert_eq!(order.end_to_end_reference, "KFXGENERATED");
    let states: Vec<_> = order.history().iter().map(|event| event.state.clone()).collect();
    assert_eq!(states, [PaymentOrderState::Draft, PaymentOrderState::Validated]);
    assert_eq!(order.id, 0, "ids are assigned when the order is stored");
}

#[test]
fn a_chosen_reference_and_bic_are_kept_normalized() {
    let draft = PaymentDraft {
        payee_bic: Some("byladem1001".into()),
        end_to_end_reference: Some(" INV-4711 ".into()),
        ..draft()
    };
    let order = validate(&draft, rules()).unwrap();
    assert_eq!(order.payee_bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!(order.end_to_end_reference, "INV-4711");
}

#[test]
fn every_problem_is_reported_by_field() {
    let draft = PaymentDraft {
        payee_name: "".into(),
        payee_iban: "DE02120300000000202052".into(),
        payee_bic: Some("XYZ".into()),
        amount: eur(0),
        purpose: "Café".into(),
        end_to_end_reference: Some("/x".into()),
        ..draft()
    };
    let problems = validate(&draft, rules()).unwrap_err();
    assert_eq!(
        problems,
        [
            PaymentProblem::PayeeName(TextError::Empty),
            PaymentProblem::PayeeIban(IbanError::Checksum),
            PaymentProblem::PayeeBic(BicError::Malformed),
            PaymentProblem::Amount(AmountError::NotPositive),
            PaymentProblem::Purpose(TextError::InvalidCharacter('é')),
            PaymentProblem::EndToEndReference(TextError::Reserved),
        ]
    );
}

#[test]
fn instant_and_dated_transfers_need_the_connection_to_offer_them() {
    let instant = PaymentDraft { kind: PaymentOrderKind::InstantTransfer, ..draft() };
    assert_eq!(validate(&instant, rules()).unwrap_err(), [PaymentProblem::InstantUnavailable]);
    assert!(validate(&instant, PaymentRules { instant_transfers: true, ..rules() }).is_ok());

    let dated = PaymentDraft { requested_execution_date: Some(d(2026, 12, 1)), ..draft() };
    assert_eq!(validate(&dated, rules()).unwrap_err(), [PaymentProblem::DatedUnavailable]);
    let allowed = PaymentRules { dated_transfers: true, ..rules() };
    assert_eq!(validate(&dated, allowed).unwrap().requested_execution_date(), Some(d(2026, 12, 1)));

    let today = PaymentDraft { requested_execution_date: Some(TODAY), ..draft() };
    assert_eq!(validate(&today, allowed).unwrap_err(), [PaymentProblem::ExecutionDate(DateError::NotInFuture)]);
    let instant_dated = PaymentDraft { requested_execution_date: Some(d(2026, 12, 1)), ..instant };
    let everything = PaymentRules { instant_transfers: true, dated_transfers: true, ..rules() };
    assert_eq!(validate(&instant_dated, everything).unwrap_err(), [PaymentProblem::DateNotAllowed]);
}

/// Whether the bank takes one to this payee is checked where it is sent.
#[test]
fn an_internal_transfer_has_no_date_and_no_bic() {
    let bic = Some("BYLADEM1001".to_string());
    let internal = PaymentDraft { kind: PaymentOrderKind::InternalTransfer, payee_bic: bic, ..draft() };
    let order = validate(&internal, rules()).unwrap();
    assert_eq!((order.kind(), order.payee_bic()), (&PaymentOrderKind::InternalTransfer, None));
    let normal = PaymentDraft { kind: PaymentOrderKind::Transfer, ..internal.clone() };
    assert_eq!(validate(&normal, rules()).unwrap().payee_bic(), Some("BYLADEM1001"));
    let everything = PaymentRules { instant_transfers: true, dated_transfers: true, ..rules() };
    let dated = PaymentDraft { requested_execution_date: Some(d(2026, 12, 1)), ..internal };
    assert_eq!(validate(&dated, everything).unwrap_err(), [PaymentProblem::DateNotAllowed]);
}

fn held_standing_order(backend_ref: &str) -> HeldStandingOrder {
    HeldStandingOrder {
        backend_ref: backend_ref.into(),
        payment: HeldPayment {
            payee_name: "Hausverwaltung".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: eur(75_000),
            purpose: "Miete".into(),
            end_to_end_reference: Some("KFX-STO".into()),
        },
        schedule: schedule(Some(d(2026, 1, 1))),
    }
}

fn held_transfer(backend_ref: &str) -> HeldTransfer {
    HeldTransfer {
        backend_ref: backend_ref.into(),
        payment: held_standing_order(backend_ref).payment,
        execution_date: d(2026, 12, 1),
    }
}

fn schedule(first: Option<Date>) -> StandingOrderSchedule {
    StandingOrderSchedule {
        period: StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: 1,
        first_execution: first,
        last_execution: None,
    }
}

#[test]
fn standing_orders_are_checked_by_their_schedule() {
    let new = PaymentDraft { kind: PaymentOrderKind::StandingOrder(schedule(Some(d(2026, 12, 1)))), ..draft() };
    assert!(validate(&new, rules()).is_ok());
    let unstarted = PaymentDraft { kind: PaymentOrderKind::StandingOrder(schedule(None)), ..draft() };
    assert_eq!(
        validate(&unstarted, rules()).unwrap_err(),
        [PaymentProblem::Schedule(ScheduleError::MissingFirstExecution)]
    );
    let change = PaymentDraft {
        kind: PaymentOrderKind::StandingOrderChange {
            held: held_standing_order("STO-1"),
            schedule: schedule(Some(d(2020, 1, 1))),
            effective: None,
        },
        ..draft()
    };
    assert!(validate(&change, rules()).is_ok(), "a running order keeps its past start");
    let dated = PaymentDraft { requested_execution_date: Some(d(2026, 12, 1)), ..new };
    assert_eq!(validate(&dated, rules()).unwrap_err(), [PaymentProblem::DateNotAllowed]);
}

#[test]
fn generated_references_are_unique_and_valid() {
    let a = generate_end_to_end_reference();
    let b = generate_end_to_end_reference();
    assert_ne!(a, b);
    assert_eq!(a.len(), 27);
    assert_eq!(sepa::validate_end_to_end_reference(&a).as_deref(), Ok(a.as_str()));
}

// -- Lifecycle ---------------------------------------------------------------

fn rejected() -> PaymentOrderState {
    PaymentOrderState::Rejected { reason: None }
}

fn not_sent() -> PaymentOrderState {
    PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None }
}

#[test]
fn the_lifecycle_allows_exactly_the_documented_transitions() {
    use PaymentOrderState::*;
    let states = [Draft, Validated, Sending, Accepted, rejected(), not_sent(), Unknown, Cancelled];
    let allowed = [
        (Draft, Validated),
        (Draft, Cancelled),
        (Validated, Draft),
        (Validated, Sending),
        (Validated, Cancelled),
        (Sending, Accepted),
        (Sending, rejected()),
        (Sending, not_sent()),
        (Sending, Unknown),
        (Sending, Cancelled),
        (Unknown, Accepted),
        (Unknown, Cancelled),
        // Only a booking proves these (see `reconcile_payment_orders`).
        (rejected(), Accepted),
        (not_sent(), Accepted),
        (Cancelled, Accepted),
    ];
    for from in &states {
        for to in &states {
            let expected = allowed.contains(&(from.clone(), to.clone()));
            assert_eq!(from.can_become(to), expected, "{from:?} -> {to:?}");
        }
    }
}

#[test]
fn nothing_ever_goes_back_to_sending() {
    use PaymentOrderState::*;
    for from in [Draft, Sending, Accepted, rejected(), not_sent(), Unknown, Cancelled] {
        assert!(!from.can_become(&Sending), "{from:?}");
    }
}

#[test]
fn final_and_open_states() {
    use PaymentOrderState::*;
    assert!(Accepted.is_final() && rejected().is_final() && not_sent().is_final() && Cancelled.is_final());
    assert!(!Unknown.is_final() && !Sending.is_final() && !Validated.is_final());
    assert!(Sending.is_open() && Unknown.is_open() && !Accepted.is_open() && !Validated.is_open());
}

#[test]
fn transitions_are_recorded_and_refused_ones_change_nothing() {
    let mut order = validate(&draft(), rules()).unwrap();
    order.transition(PaymentOrderState::Sending, Timestamp(NOW.0 + 5)).unwrap();
    let before = order.clone();
    let error = order.transition(PaymentOrderState::Validated, Timestamp(NOW.0 + 6)).unwrap_err();
    assert_eq!(
        error,
        PaymentOrderError::InvalidTransition { from: PaymentOrderState::Sending, to: PaymentOrderState::Validated }
    );
    assert_eq!(order, before);
    assert_eq!(
        order.history().last(),
        Some(&PaymentOrderEvent { at: Timestamp(NOW.0 + 5), state: PaymentOrderState::Sending })
    );
}

#[test]
fn an_order_without_history_is_not_decoded() {
    let order = validate(&draft(), rules()).unwrap();
    let encoded = postcard::to_allocvec(&order).unwrap();
    assert_eq!(postcard::from_bytes::<PaymentOrder>(&encoded).unwrap(), order);
    let empty = PaymentOrder { history: Vec::new(), ..order };
    let encoded = postcard::to_allocvec(&empty).unwrap();
    assert!(postcard::from_bytes::<PaymentOrder>(&encoded).is_err());
}

// -- Stored orders -----------------------------------------------------------

fn database() -> Database {
    let mut db = Database::empty();
    db.add_account("Bank", "Checking".into(), AccountType::Checking, eur(100_000));
    db
}

/// A validated order, ready to be stored.
fn checked(draft: &PaymentDraft) -> PaymentOrder {
    PaymentOrder::validate_draft(draft, rules(), generate_end_to_end_reference, NOW).unwrap()
}

fn outcome(state: PaymentOrderState) -> PaymentOutcome {
    PaymentOutcome {
        state,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: crate::BankExtras::default(),
    }
}

#[test]
fn an_order_is_stored_under_the_id_reserved_for_it() {
    let mut db = database();
    let mut reviewed = checked(&draft());
    let id = db.reserve_payment_order_id(&mut reviewed).unwrap();
    assert_eq!(db.reserve_payment_order_id(&mut reviewed), Ok(id), "kept once reserved");
    // An order validated meanwhile gets its own id.
    let other = db.add_payment_order(checked(&draft()), NOW).unwrap();
    assert_ne!(other, id);

    assert_eq!(db.add_payment_order(reviewed.clone(), NOW), Ok(id));
    assert_eq!(db.payment_order(id).unwrap().id(), id);
    assert_eq!(db.add_payment_order(reviewed, NOW), Err(PaymentOrderError::IdTaken), "never stored twice");
}

#[test]
fn only_a_validated_order_gets_an_id_reserved() {
    let mut db = database();
    let mut sent = checked(&draft());
    sent.transition(PaymentOrderState::Sending, NOW).unwrap();
    assert_eq!(db.reserve_payment_order_id(&mut sent), Err(PaymentOrderError::NotValidated));
    assert_eq!(sent.id(), 0);
}

#[test]
fn only_validated_orders_are_stored_and_become_sending() {
    let mut db = database();
    let mut sent = checked(&draft());
    sent.transition(PaymentOrderState::Sending, NOW).unwrap();
    assert_eq!(db.add_payment_order(sent, NOW), Err(PaymentOrderError::NotValidated));
    let unknown_account = PaymentDraft { account_id: 99, ..draft() };
    assert_eq!(db.add_payment_order(checked(&unknown_account), NOW), Err(PaymentOrderError::UnknownAccount(99)));
    let id = db.add_payment_order(checked(&draft()), Timestamp(NOW.0 + 3)).unwrap();
    assert_eq!(id, 1);
    let stored = db.payment_order(id).unwrap();
    assert_eq!(*stored.state(), PaymentOrderState::Sending);
    assert_eq!(stored.history().last().unwrap().at, Timestamp(NOW.0 + 3));
}

#[test]
fn a_generated_reference_is_never_stored_twice() {
    let mut db = database();
    let order = checked(&draft());
    assert!(!db.is_reference_taken(&order));
    db.add_payment_order(order.clone(), NOW).unwrap();
    assert!(db.is_reference_taken(&order));
    assert_eq!(db.add_payment_order(order, NOW), Err(PaymentOrderError::DuplicateReference));
    // A reference the user chose (an invoice number) may repeat.
    let chosen = PaymentDraft { end_to_end_reference: Some("INV-1".into()), ..draft() };
    db.add_payment_order(checked(&chosen), NOW).unwrap();
    assert!(!db.is_reference_taken(&checked(&chosen)));
    db.add_payment_order(checked(&chosen), NOW).unwrap();
}

#[test]
fn changes_of_a_standing_order_keep_its_generated_reference() {
    let mut db = database();
    let created =
        checked(&PaymentDraft { kind: PaymentOrderKind::StandingOrder(schedule(Some(d(2026, 12, 1)))), ..draft() });
    let reference = created.end_to_end_reference().to_owned();
    db.add_payment_order(created, NOW).unwrap();
    // The bank's standing order carries the reference; editing it does too.
    let change = |backend_ref: &str| {
        checked(&PaymentDraft {
            kind: PaymentOrderKind::StandingOrderChange {
                held: held_standing_order(backend_ref),
                schedule: schedule(None),
                effective: None,
            },
            end_to_end_reference: Some(reference.clone()),
            ..draft()
        })
    };
    db.add_payment_order(change("STO-1"), NOW).unwrap();
    db.add_payment_order(change("STO-1"), NOW).unwrap();
    // Another bank standing order with it, or a new order, is refused.
    assert_eq!(db.add_payment_order(change("STO-2"), NOW), Err(PaymentOrderError::DuplicateReference));
    let transfer = checked(&PaymentDraft { end_to_end_reference: Some(reference.clone()), ..draft() });
    assert_eq!(db.add_payment_order(transfer, NOW), Err(PaymentOrderError::DuplicateReference));
    let created_again = checked(&PaymentDraft {
        kind: PaymentOrderKind::StandingOrder(schedule(Some(d(2026, 12, 1)))),
        end_to_end_reference: Some(reference),
        ..draft()
    });
    assert_eq!(db.add_payment_order(created_again, NOW), Err(PaymentOrderError::DuplicateReference));
}

#[test]
fn a_changed_transfer_on_a_later_date_needs_its_new_date() {
    let kind = PaymentOrderKind::ScheduledTransferChange { held: held_transfer("CSE-1") };
    let undated = PaymentDraft { kind: kind.clone(), ..draft() };
    assert_eq!(validate(&undated, rules()).unwrap_err(), [PaymentProblem::DateRequired]);
    let past = PaymentDraft { kind: kind.clone(), requested_execution_date: Some(TODAY), ..draft() };
    assert_eq!(validate(&past, rules()).unwrap_err(), [PaymentProblem::ExecutionDate(DateError::NotInFuture)]);
    let later = PaymentDraft { kind, requested_execution_date: Some(d(2026, 12, 2)), ..draft() };
    assert_eq!(validate(&later, rules()).unwrap().requested_execution_date(), Some(d(2026, 12, 2)));
}

#[test]
fn suspensions_and_deletions_show_the_held_order_and_arent_entered() {
    let held = held_standing_order("STO-1");
    let deletion = PaymentOrder::for_held_order(
        1,
        PaymentOrderKind::StandingOrderDeletion { held: held.clone(), effective: None },
        TODAY,
        NOW,
    )
    .unwrap();
    assert_eq!(*deletion.state(), PaymentOrderState::Validated);
    assert_eq!((deletion.payee_name(), deletion.amount()), ("Hausverwaltung", eur(75_000)));
    assert_eq!(deletion.end_to_end_reference(), "KFX-STO");
    assert_eq!(deletion.schedule(), Some(&held.schedule));
    assert!(!deletion.pays() && !deletion.is_transfer());

    let dated = PaymentOrder::for_held_order(
        1,
        PaymentOrderKind::ScheduledTransferDeletion { held: held_transfer("CSE-1") },
        TODAY,
        NOW,
    )
    .unwrap();
    assert_eq!(dated.requested_execution_date(), Some(d(2026, 12, 1)));

    let never = PaymentOrderKind::StandingOrderSuspension {
        held: held.clone(),
        suspension: StandingOrderSuspension::Executions(0),
    };
    assert_eq!(PaymentOrder::for_held_order(1, never, TODAY, NOW).unwrap_err(), PaymentProblem::NotEntered);
    assert_eq!(
        PaymentOrder::for_held_order(1, PaymentOrderKind::Transfer, TODAY, NOW).unwrap_err(),
        PaymentProblem::NotEntered
    );
    let entered = PaymentDraft { kind: PaymentOrderKind::StandingOrderDeletion { held, effective: None }, ..draft() };
    assert_eq!(validate(&entered, rules()).unwrap_err(), [PaymentProblem::NotEntered]);
}

/// The bank would refuse it, or take it for one of an earlier execution.
#[test]
fn a_suspension_until_a_date_needs_a_later_day() {
    let until = |date| {
        let suspension = StandingOrderSuspension::Until(date);
        let kind = PaymentOrderKind::StandingOrderSuspension { held: held_standing_order("STO-1"), suspension };
        PaymentOrder::for_held_order(1, kind, TODAY, NOW)
    };
    for date in [TODAY.add_days(-30), TODAY] {
        assert_eq!(until(date).unwrap_err(), PaymentProblem::ExecutionDate(DateError::NotInFuture), "{date}");
    }
    assert!(until(TODAY.add_days(1)).is_ok());
    assert!(until(TODAY.add_days(sepa::MAX_SCHEDULE_DAYS)).is_ok());
    let error = until(TODAY.add_days(sepa::MAX_SCHEDULE_DAYS + 1)).unwrap_err();
    assert_eq!(error, PaymentProblem::ExecutionDate(DateError::TooFarAhead));
}

#[test]
fn a_dated_deletion_or_change_of_a_standing_order_applies_from_a_later_day() {
    let held = held_standing_order("STO-1");
    let deletion = |effective| PaymentOrderKind::StandingOrderDeletion { held: held.clone(), effective };
    let later = PaymentOrder::for_held_order(1, deletion(Some(d(2026, 12, 1))), TODAY, NOW).unwrap();
    assert_eq!(later.kind, deletion(Some(d(2026, 12, 1))));
    assert_eq!(
        PaymentOrder::for_held_order(1, deletion(Some(TODAY)), TODAY, NOW).unwrap_err(),
        PaymentProblem::ExecutionDate(DateError::NotInFuture)
    );

    let change = |effective| PaymentOrderKind::StandingOrderChange {
        held: held.clone(),
        schedule: held.schedule.clone(),
        effective,
    };
    let today = PaymentDraft { kind: change(Some(TODAY)), ..draft() };
    assert_eq!(validate(&today, rules()).unwrap_err(), [PaymentProblem::ExecutionDate(DateError::NotInFuture)]);
    let later = PaymentDraft { kind: change(Some(d(2026, 12, 1))), ..draft() };
    assert!(validate(&later, rules()).is_ok());
}

#[test]
fn actions_on_an_order_the_bank_holds_keep_its_reference() {
    let mut db = database();
    let dated_draft = PaymentDraft { requested_execution_date: Some(d(2026, 12, 1)), ..draft() };
    let dated_rules = PaymentRules { dated_transfers: true, ..rules() };
    let dated_order =
        || PaymentOrder::validate_draft(&dated_draft, dated_rules, generate_end_to_end_reference, NOW).unwrap();
    let dated = dated_order();
    let reference = dated.end_to_end_reference().to_owned();
    db.add_payment_order(dated, NOW).unwrap();
    let mut held = held_transfer("CSE-1");
    held.payment.end_to_end_reference = Some(reference.clone());
    let delete = |held: HeldTransfer| {
        PaymentOrder::for_held_order(1, PaymentOrderKind::ScheduledTransferDeletion { held }, TODAY, NOW).unwrap()
    };
    db.add_payment_order(delete(held.clone()), NOW).unwrap();
    db.add_payment_order(delete(held.clone()), NOW).unwrap();
    // A deletion doesn't pay: it is no double payment of the transfer.
    let again = dated_order();
    assert!(db.similar_orders(&again, NOW).iter().all(|order| order.pays()));
    held.backend_ref = "CSE-2".into();
    assert_eq!(db.add_payment_order(delete(held), NOW), Err(PaymentOrderError::DuplicateReference));
}

#[test]
fn outcomes_are_recorded_once_with_their_details() {
    let mut db = database();
    let id = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let accepted = PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika M.".into()) }),
        payee_warning_accepted: true,
        instant_status: None,
        extras: crate::BankExtras::default(),
    };
    db.record_payment_outcome(id, accepted.clone(), Timestamp(NOW.0 + 60)).unwrap();
    let order = db.payment_order(id).unwrap();
    assert_eq!(*order.state(), PaymentOrderState::Accepted);
    assert!(order.payee_warning_accepted());
    assert!(matches!(order.payee_verification(), Some(PayeeVerification::CloseMatch { .. })));
    assert!(db.record_payment_outcome(id, accepted, Timestamp(NOW.0 + 61)).is_err(), "only once");
    assert_eq!(db.record_payment_outcome(99, outcome(rejected()), NOW), Err(PaymentOrderError::UnknownOrder(99)));
}

#[test]
fn an_order_that_never_reached_the_bank_says_why() {
    let mut db = database();
    let id = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let state = PaymentOrderState::NotSent {
        reason: NotSentReason::BadCredentials,
        bank_message: Some("9942 PIN falsch".into()),
    };
    db.record_payment_outcome(id, outcome(state.clone()), NOW).unwrap();
    assert_eq!(*db.payment_order(id).unwrap().state(), state);
    assert!(state.is_final() && !state.is_open());
}

#[test]
fn orders_left_sending_become_unknown_after_a_restart() {
    let mut db = database();
    let open = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let done = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(done, outcome(PaymentOrderState::Accepted), NOW).unwrap();

    assert_eq!(db.recover_interrupted_payments(Timestamp(NOW.0 + 100)), [open]);
    assert_eq!(*db.payment_order(open).unwrap().state(), PaymentOrderState::Unknown);
    assert_eq!(*db.payment_order(done).unwrap().state(), PaymentOrderState::Accepted);
    assert!(db.recover_interrupted_payments(Timestamp(NOW.0 + 200)).is_empty());
}

/// A restored backup may hold orders that were sent after it was made:
/// every unfinished one gets an unknown outcome (never sent again); those
/// already unknown or final stay as they are.
#[test]
fn a_restore_makes_every_unfinished_order_unknown() {
    let mut db = database();
    let sending = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let unknown = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(unknown, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    let accepted = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(accepted, outcome(PaymentOrderState::Accepted), NOW).unwrap();
    let unknown_history = db.payment_order(unknown).unwrap().history().len();
    assert_eq!(db.orders_settled_by_a_restore(), 1, "counted as settled: the already unknown one not");

    assert_eq!(db.settle_after_restore(Timestamp(NOW.0 + 100)), 1);

    let order = db.payment_order(sending).unwrap();
    assert_eq!(*order.state(), PaymentOrderState::Unknown);
    assert_eq!(order.history().last().unwrap().at, Timestamp(NOW.0 + 100));
    assert_eq!(db.payment_order(unknown).unwrap().history().len(), unknown_history, "already unknown");
    assert_eq!(*db.payment_order(accepted).unwrap().state(), PaymentOrderState::Accepted);
    assert_eq!(db.settle_after_restore(Timestamp(NOW.0 + 200)), 0);
    assert_eq!(db.orders_settled_by_a_restore(), 0);
}

#[test]
fn the_user_resolves_unknown_outcomes_only() {
    let mut db = database();
    let id = db.add_payment_order(checked(&draft()), NOW).unwrap();
    assert!(db.resolve_unknown_payment(id, true, NOW).is_err(), "still sending");
    db.record_payment_outcome(id, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    db.resolve_unknown_payment(id, false, NOW).unwrap();
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Cancelled);
    assert!(db.resolve_unknown_payment(id, true, NOW).is_err(), "final");
}

#[test]
fn only_finished_orders_can_be_removed() {
    let mut db = database();
    let id = db.add_payment_order(checked(&draft()), NOW).unwrap();
    assert_eq!(db.remove_payment_order(id), Err(PaymentOrderError::StillOpen));
    db.record_payment_outcome(id, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    assert_eq!(db.remove_payment_order(id), Err(PaymentOrderError::StillOpen));
    db.resolve_unknown_payment(id, true, NOW).unwrap();
    db.remove_payment_order(id).unwrap();
    assert!(db.payment_order(id).is_none());
}

#[test]
fn orders_are_listed_newest_first_and_go_with_their_account() {
    let mut db = database();
    let first = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let second = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let ids: Vec<u64> = db.payment_orders().map(PaymentOrder::id).collect();
    assert_eq!(ids, [second, first]);
    assert!(db.remove_account(1));
    assert_eq!(db.payment_orders().count(), 0);
}

// -- Reconciliation ----------------------------------------------------------

fn matched(ids: &[u64]) -> Reconciliation {
    Reconciliation { matched: ids.to_vec(), executed_despite: Vec::new() }
}

fn booking(reference: Option<&str>, minor: i64, date: Date, status: BookingStatus) -> Transaction {
    Transaction {
        amount: eur(minor),
        booking_date: date,
        status,
        end_to_end_reference: reference.map(Into::into),
        ..Transaction::default()
    }
}

/// A database with one sent order in `state`; returns it and the order's
/// id and reference.
fn sent(state: PaymentOrderState) -> (Database, u64, String) {
    let mut db = database();
    let id = db.add_payment_order(checked(&draft()), NOW).unwrap();
    if state != PaymentOrderState::Sending {
        db.record_payment_outcome(id, outcome(state), NOW).unwrap();
    }
    let reference = db.payment_order(id).unwrap().end_to_end_reference().to_owned();
    (db, id, reference)
}

#[test]
fn a_booking_with_the_reference_and_amount_resolves_an_unknown_outcome() {
    let (mut db, id, reference) = sent(PaymentOrderState::Unknown);
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();

    assert_eq!(db.reconcile_payment_orders(1, Timestamp(NOW.0 + 86_400)), matched(&[id]));
    let order = db.payment_order(id).unwrap();
    assert_eq!(*order.state(), PaymentOrderState::Accepted);
    assert_eq!(order.matched_transaction_id(), Some(tx));
    assert_eq!(order.executed_despite(), None, "an unknown outcome is no contradiction");
    assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default(), "matched once");
}

#[test]
fn accepted_orders_get_their_booking_too() {
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), matched(&[id]));
    assert_eq!(db.payment_order(id).unwrap().matched_transaction_id(), Some(tx));
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Accepted);
    assert_eq!(db.payment_order_booked_by(tx).map(PaymentOrder::id), Some(id));
    assert!(db.payment_order_booked_by(tx + 1).is_none());
}

#[test]
fn bookings_that_dont_fit_exactly_are_not_matched() {
    for (reference, minor, date, status) in [
        (None, -12_345, d(2026, 11, 17), BookingStatus::Booked),
        (Some("KFXOTHER"), -12_345, d(2026, 11, 17), BookingStatus::Booked),
        (Some("*"), 12_345, d(2026, 11, 17), BookingStatus::Booked),
        (Some("*"), -12_346, d(2026, 11, 17), BookingStatus::Booked),
        (Some("*"), -12_345, d(2026, 11, 14), BookingStatus::Booked),
        (Some("*"), -12_345, d(2026, 11, 17), BookingStatus::Pending),
        (Some("*"), -12_345, d(2026, 11, 17), BookingStatus::Future),
    ] {
        let (mut db, id, own) = sent(PaymentOrderState::Unknown);
        let reference = reference.map(|r| if r == "*" { own.as_str() } else { r });
        db.add_transaction(1, booking(reference, minor, date, status)).unwrap();
        assert_eq!(
            db.reconcile_payment_orders(1, NOW),
            Reconciliation::default(),
            "{reference:?} {minor} {date:?} {status:?}"
        );
        assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Unknown);
    }
}

#[test]
fn an_ambiguous_match_is_left_alone() {
    let (mut db, id, reference) = sent(PaymentOrderState::Unknown);
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 18), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default());
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Unknown);
}

#[test]
fn orders_still_sending_are_never_matched() {
    let (mut db, id, reference) = sent(PaymentOrderState::Sending);
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default());
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending);
}

#[test]
fn a_booking_proves_an_order_recorded_as_not_executed_was_executed() {
    for state in [rejected(), not_sent(), PaymentOrderState::Cancelled] {
        let (mut db, id, reference) = sent(state.clone());
        let tx =
            db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
        let later = Timestamp(NOW.0 + 86_400);
        assert_eq!(
            db.reconcile_payment_orders(1, later),
            Reconciliation { matched: vec![id], executed_despite: vec![id] },
            "{state:?}"
        );
        let order = db.payment_order(id).unwrap();
        assert_eq!(*order.state(), PaymentOrderState::Accepted);
        assert_eq!(order.matched_transaction_id(), Some(tx));
        assert_eq!(order.executed_despite(), Some(&state));
        assert_eq!(order.history().last().unwrap().at, later);
    }
}

#[test]
fn a_user_resolution_is_corrected_by_the_booking() {
    let (mut db, id, reference) = sent(PaymentOrderState::Unknown);
    db.resolve_unknown_payment(id, false, NOW).unwrap();
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW).executed_despite, [id]);
    assert_eq!(db.payment_order(id).unwrap().executed_despite(), Some(&PaymentOrderState::Cancelled));
}

#[test]
fn unsuccessful_orders_with_a_chosen_reference_are_not_matched() {
    // The user's own reference may belong to another payment.
    let mut db = database();
    let chosen = PaymentDraft { end_to_end_reference: Some("INV-1".into()), ..draft() };
    let id = db.add_payment_order(checked(&chosen), NOW).unwrap();
    db.record_payment_outcome(id, outcome(rejected()), NOW).unwrap();
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default());
    assert_eq!(*db.payment_order(id).unwrap().state(), rejected());
}

#[test]
fn a_chosen_reference_starting_like_a_generated_one_is_still_the_users() {
    // "KFX-…" was typed, not generated: a booking with it may be another
    // payment the user made with the same reference.
    for typed in ["KFX-INV-1", "KFX0123456789ABCDEF01234", "KFX0123456789abcdef012345"] {
        assert!(!is_generated_reference(typed), "{typed}");
        let mut db = database();
        let chosen = PaymentDraft { end_to_end_reference: Some(typed.into()), ..draft() };
        let id = db.add_payment_order(checked(&chosen), NOW).unwrap();
        db.record_payment_outcome(id, outcome(rejected()), NOW).unwrap();
        db.add_transaction(1, booking(Some(typed), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
        assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default(), "{typed}");
        assert_eq!(*db.payment_order(id).unwrap().state(), rejected());
    }
    assert!(is_generated_reference(&generate_end_to_end_reference()));
}

#[test]
fn two_orders_with_the_same_chosen_reference_claim_different_bookings() {
    let mut db = database();
    let chosen = PaymentDraft { end_to_end_reference: Some("INV-1".into()), ..draft() };
    let first = db.add_payment_order(checked(&chosen), NOW).unwrap();
    let second = db.add_payment_order(checked(&chosen), NOW).unwrap();
    for id in [first, second] {
        db.record_payment_outcome(id, outcome(PaymentOrderState::Accepted), NOW).unwrap();
    }
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    // Both orders fit the one booking: the first takes it, the second has
    // nothing left.
    assert_eq!(db.reconcile_payment_orders(1, NOW).matched.len(), 1);
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 18), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW).matched.len(), 1);
    let matched: Vec<_> = db.payment_orders().map(PaymentOrder::matched_transaction_id).collect();
    assert!(matched.iter().all(Option::is_some) && matched[0] != matched[1]);
}

#[test]
fn a_retry_with_the_same_chosen_reference_gets_the_booking() {
    // First attempt: outcome unknown; the user sent it again, accepted.
    let mut db = database();
    let chosen = PaymentDraft { end_to_end_reference: Some("INV-1".into()), ..draft() };
    let first = db.add_payment_order(checked(&chosen), NOW).unwrap();
    db.record_payment_outcome(first, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    let retry = db.add_payment_order(checked(&chosen), NOW).unwrap();
    db.record_payment_outcome(retry, outcome(PaymentOrderState::Accepted), NOW).unwrap();
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();

    assert_eq!(db.reconcile_payment_orders(1, NOW), matched(&[retry]));
    assert_eq!(*db.payment_order(first).unwrap().state(), PaymentOrderState::Unknown, "left to the user");
    // A second booking: the unknown one may be matched now that no other
    // open order shares its reference.
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 18), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), matched(&[first]));
}

#[test]
fn an_unknown_order_with_its_own_chosen_reference_is_resolved() {
    let mut db = database();
    let chosen = PaymentDraft { end_to_end_reference: Some("INV-1".into()), ..draft() };
    let id = db.add_payment_order(checked(&chosen), NOW).unwrap();
    db.record_payment_outcome(id, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    // Another order with the same reference but another amount is no rival.
    let other = PaymentDraft { amount: eur(1), ..chosen };
    let other = db.add_payment_order(checked(&other), NOW).unwrap();
    db.record_payment_outcome(other, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    db.add_transaction(1, booking(Some("INV-1"), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), matched(&[id]));
}

#[test]
fn similar_open_or_recent_orders_are_found() {
    let mut db = database();
    let unknown = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(unknown, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    let accepted = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(accepted, outcome(PaymentOrderState::Accepted), NOW).unwrap();
    let refused = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(refused, outcome(rejected()), NOW).unwrap();
    let sending = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let elsewhere = PaymentDraft { payee_iban: "DE89370400440532013000".into(), ..draft() };
    db.add_payment_order(checked(&elsewhere), NOW).unwrap();
    db.add_payment_order(checked(&PaymentDraft { amount: eur(12_346), ..draft() }), NOW).unwrap();

    let new = checked(&draft());
    let ids = |now| db.similar_orders(&new, now).into_iter().map(PaymentOrder::id).collect::<Vec<_>>();
    assert_eq!(ids(Timestamp(NOW.0 + 3_600)), [sending, accepted, unknown]);
    // A day later, the accepted one is no longer worth a reminder; open
    // ones always are.
    assert_eq!(ids(Timestamp(NOW.0 + 86_401)), [sending, unknown]);
}

/// Regression: an instant transfer the bank accepted but whose execution
/// failed was kept as plain `Accepted`, so the reminder of similar orders
/// (and "Payment Orders") treated money that never moved as paid.
#[test]
fn a_failed_instant_transfer_is_kept_as_such_and_never_counts_as_paid() {
    let mut db = database();
    let failed = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let instant = |status| PaymentOutcome { instant_status: Some(status), ..outcome(PaymentOrderState::Accepted) };
    db.record_payment_outcome(failed, instant(InstantStatus::Failed), NOW).unwrap();
    let in_process = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(in_process, instant(InstantStatus::InProcess), NOW).unwrap();

    assert_eq!(db.payment_order(failed).unwrap().instant_status(), Some(InstantStatus::Failed));
    let new = checked(&draft());
    let similar: Vec<u64> = db.similar_orders(&new, NOW).into_iter().map(PaymentOrder::id).collect();
    assert_eq!(similar, [in_process], "a failed one moved no money");
}

/// What `tx` keeps of the order it was matched with.
fn kept_payee(db: &Database, tx: u64) -> [Option<&str>; 3] {
    let extras = &db.transaction(tx).unwrap().extras;
    [keys::ORDER_PAYEE_NAME, keys::ORDER_PAYEE_IBAN, keys::ORDER_PAYEE_BIC].map(|key| extras.text(key))
}

#[test]
fn a_matched_booking_keeps_who_the_bank_doesnt_name() {
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let order = db.payment_order(id).unwrap().clone();
    let payee = [Some(order.payee_name()), Some(order.payee_iban()), order.payee_bic()];
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked)).unwrap();

    db.reconcile_payment_orders(1, NOW);

    assert_eq!(kept_payee(&db, tx), payee);
    db.remove_payment_order(id).unwrap();
    assert_eq!(kept_payee(&db, tx), payee);
    assert!(db.transaction(tx).unwrap().counterparty_iban.is_none(), "not taken for the bank's");
}

/// Matched before this was kept: at the latest when the order goes.
#[test]
fn an_order_that_goes_leaves_its_payee() {
    for with_account in [false, true] {
        let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
        let wallet = db.add_account("Cash", "Wallet".into(), crate::AccountType::Cash, eur(0));
        let tx = booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked);
        let tx = db.add_transaction(1, tx).unwrap();
        db.reconcile_payment_orders(1, NOW);
        db.transaction_mut(tx).unwrap().extras = BankExtras::default();
        if with_account {
            let moved = db.transaction(tx).unwrap().clone();
            db.update_transaction(tx, wallet, moved).unwrap();
            assert!(db.remove_account(1));
        } else {
            db.remove_payment_order(id).unwrap();
        }
        assert!(kept_payee(&db, tx)[1].is_some(), "{with_account}");
    }
}

#[test]
fn a_payee_the_bank_names_isnt_kept_again() {
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let order = db.payment_order(id).unwrap().clone();
    let tx = Transaction {
        counterparty: "Erika".into(),
        counterparty_iban: Some(order.payee_iban().to_owned()),
        counterparty_bic: Some("BYLADEM1001".into()),
        ..booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked)
    };
    let tx = db.add_transaction(1, tx).unwrap();
    db.reconcile_payment_orders(1, NOW);
    db.remove_payment_order(id).unwrap();
    assert_eq!(kept_payee(&db, tx), [None; 3]);
}

/// An instant transfer the bank accepted, which said it stands at `status`.
fn instant(status: Option<InstantStatus>) -> (Database, u64, String) {
    let mut db = database();
    let draft = PaymentDraft { kind: PaymentOrderKind::InstantTransfer, ..draft() };
    let order = validate(&draft, PaymentRules { instant_transfers: true, ..rules() }).unwrap();
    let reference = order.end_to_end_reference().to_owned();
    let id = db.add_payment_order(order, NOW).unwrap();
    let mut extras = BankExtras::builder();
    extras.text(keys::ORDER_ID, "IP-1").put(keys::PAYMENT_STATUS, 3);
    let outcome =
        PaymentOutcome { instant_status: status, extras: extras.build(), ..outcome(PaymentOrderState::Accepted) };
    db.record_payment_outcome(id, outcome, NOW).unwrap();
    (db, id, reference)
}

/// The bank's id by which it is asked about `id`, `days` after sending.
fn asked_by(db: &Database, id: u64, days: i64) -> Option<&str> {
    db.payment_order(id).unwrap().open_instant_status(TODAY.add_days(days))
}

const DAY: i64 = 24 * 60 * 60;

#[test]
fn only_an_instant_transfer_in_process_is_asked_about_again_and_for_two_weeks() {
    let (db, id, _) = instant(Some(InstantStatus::InProcess));
    assert_eq!(asked_by(&db, id, 0), Some("IP-1"));
    assert_eq!(asked_by(&db, id, 14), Some("IP-1"));
    assert_eq!(asked_by(&db, id, 15), None);
    assert_eq!(asked_by(&db, id, -1), Some("IP-1"), "the clock was wrong");

    for status in [None, Some(InstantStatus::Executed), Some(InstantStatus::Failed)] {
        let (db, id, _) = instant(status);
        assert_eq!(asked_by(&db, id, 0), None, "{status:?}");
    }
    // Without the bank's id there is nothing to ask by.
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    db.payment_order_mut(id).unwrap().extras = BankExtras::default();
    assert_eq!(asked_by(&db, id, 0), None);
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    db.payment_order_mut(id).unwrap().kind = PaymentOrderKind::Transfer;
    assert_eq!(asked_by(&db, id, 0), None, "no instant transfer");
}

#[test]
fn an_instant_status_only_goes_forward() {
    let at = |seconds| Timestamp(NOW.0 + seconds);
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    let report = |db: &Database| db.payment_order(id).unwrap().instant_report().unwrap();
    let code = |db: &Database| db.payment_order(id).unwrap().extras().get(keys::PAYMENT_STATUS);
    assert_eq!(report(&db), InstantReport { status: InstantStatus::InProcess, at: Some(NOW) }, "right after sending");

    assert!(!db.record_instant_status(id, InstantStatus::InProcess, Some(4), at(60)));
    assert_eq!(report(&db), InstantReport { status: InstantStatus::InProcess, at: Some(at(60)) });
    assert_eq!(code(&db), Some(4));
    for (last, last_code) in [(InstantStatus::Executed, 7), (InstantStatus::Failed, 9)] {
        let mut db = db.clone();
        assert!(db.record_instant_status(id, last, Some(last_code), at(120)));
        let settled = InstantReport { status: last, at: Some(at(120)) };
        assert_eq!((report(&db), code(&db)), (settled, Some(last_code)));
        for later in [InstantStatus::InProcess, InstantStatus::Executed, InstantStatus::Failed] {
            assert!(!db.record_instant_status(id, later, Some(1), at(180)));
            assert_eq!((report(&db), code(&db)), (settled, Some(last_code)), "{last:?} stays, not {later:?}");
        }
        assert_eq!(asked_by(&db, id, 0), None);
    }
    // The answer to the last question may come after the two weeks.
    assert!(db.clone().record_instant_status(id, InstantStatus::Executed, None, at(15 * DAY)));
    assert!(!db.record_instant_status(id + 1, InstantStatus::Executed, None, at(60)), "no such order");
    let (mut unasked, id, _) = instant(None);
    assert!(!unasked.record_instant_status(id, InstantStatus::Executed, None, at(60)));
}

/// After a question that cost the dialog the bank isn't asked on that day.
#[test]
fn a_paused_question_waits_for_the_next_day() {
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    assert_eq!(db.payment_order(id).unwrap().instant_status_asked_at(), NOW, "when it was sent");
    let later = Timestamp(NOW.0 + DAY);
    db.note_instant_status_asked(id, later);
    assert_eq!(db.payment_order(id).unwrap().instant_status_asked_at(), later);
    assert_eq!(db.payment_order(id).unwrap().instant_report().unwrap().at, Some(NOW), "the bank said nothing");

    db.pause_instant_status(id, TODAY.add_days(1));
    assert_eq!([0, 1, 2].map(|days| asked_by(&db, id, days)), [Some("IP-1"), None, Some("IP-1")]);
    db.pause_instant_status(id, TODAY.add_days(2));
    assert_eq!([1, 2, 3].map(|days| asked_by(&db, id, days)), [Some("IP-1"), None, Some("IP-1")]);

    let (mut settled, id, _) = instant(Some(InstantStatus::Executed));
    let before = settled.payment_order(id).unwrap().clone();
    settled.pause_instant_status(id, TODAY);
    settled.note_instant_status_asked(id, later);
    assert_eq!(settled.payment_order(id).unwrap(), &before);
}

/// Whatever happened once may have had another cause; the second time without
/// an answer in between, asking isn't worth it.
#[test]
fn asking_that_cost_something_is_paused_first_and_then_given_up() {
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    db.instant_status_cost_something(id, TODAY);
    assert_eq!([0, 1].map(|days| asked_by(&db, id, days)), [None, Some("IP-1")]);

    assert!(!db.record_instant_status(id, InstantStatus::InProcess, Some(3), Timestamp(NOW.0 + DAY)));
    db.instant_status_cost_something(id, TODAY.add_days(2));
    assert_eq!([2, 3].map(|days| asked_by(&db, id, days)), [None, Some("IP-1")], "the bank had answered");

    db.instant_status_cost_something(id, TODAY.add_days(3));
    assert_eq!([3, 4, 10].map(|days| asked_by(&db, id, days)), [None; 3]);
}

/// Given up, because the bank wants a TAN for the answer or the account left
/// the bank, a transfer keeps its last status, and a late answer is none.
#[test]
fn an_instant_status_given_up_stays_as_it_is() {
    let (mut db, id, _) = instant(Some(InstantStatus::InProcess));
    let before = db.payment_order(id).unwrap().instant_report();
    db.give_up_instant_status(id);
    assert_eq!(asked_by(&db, id, 0), None);
    assert!(!db.record_instant_status(id, InstantStatus::Executed, Some(7), NOW));
    assert_eq!(db.payment_order(id).unwrap().instant_report(), before);

    let (mut settled, id, _) = instant(Some(InstantStatus::Executed));
    let before = settled.payment_order(id).unwrap().clone();
    settled.give_up_instant_status(id);
    assert_eq!(settled.payment_order(id).unwrap(), &before, "nothing to give up");
}

#[test]
fn a_transaction_keeps_the_status_of_the_instant_transfer_it_booked() {
    for status in [InstantStatus::Executed, InstantStatus::InProcess, InstantStatus::Failed] {
        let (mut db, id, reference) = instant(Some(status));
        let tx = booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked);
        // The bank names the payee, so only the status is left to keep.
        let order = db.payment_order(id).unwrap();
        let tx = Transaction {
            counterparty: order.payee_name().into(),
            counterparty_iban: Some(order.payee_iban().into()),
            ..tx
        };
        let tx = db.add_transaction(1, tx).unwrap();
        db.reconcile_payment_orders(1, NOW);
        let kept = |db: &Database| db.transaction(tx).unwrap().kept_instant_report();
        assert_eq!(kept(&db), None, "the order says it");
        db.remove_payment_order(id).unwrap();
        assert_eq!(kept(&db), Some(InstantReport { status, at: Some(NOW) }));
    }
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 16), BookingStatus::Booked)).unwrap();
    db.reconcile_payment_orders(1, NOW);
    db.remove_payment_order(id).unwrap();
    assert_eq!(db.transaction(tx).unwrap().kept_instant_report(), None, "a transfer that wasn't instant");
}

#[test]
fn removing_the_booking_forgets_the_match() {
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    db.reconcile_payment_orders(1, NOW);
    db.remove_transaction(tx).unwrap();
    assert_eq!(db.payment_order(id).unwrap().matched_transaction_id(), None);
}

#[test]
fn removing_the_booking_with_others_forgets_the_match() {
    let (mut db, id, reference) = sent(PaymentOrderState::Accepted);
    let other = db.add_transaction(1, booking(None, -100, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    let tx = db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    db.reconcile_payment_orders(1, NOW);
    db.remove_transactions(&[other].into()).unwrap();
    assert_eq!(db.payment_order(id).unwrap().matched_transaction_id(), Some(tx), "another booking went");

    db.remove_transactions(&[other, tx].into()).unwrap();
    assert_eq!(db.payment_order(id).unwrap().matched_transaction_id(), None);
}

#[test]
fn the_backends_record_settles_what_the_app_left_open() {
    let mut db = database();
    let sending = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let in_doubt = db.add_payment_order(checked(&draft()), NOW).unwrap();
    let refused = db.add_payment_order(checked(&draft()), NOW).unwrap();
    db.record_payment_outcome(refused, outcome(rejected()), NOW).unwrap();

    assert_eq!(db.confirm_payment_accepted(sending, NOW), Ok(true));
    assert_eq!(db.confirm_payment_accepted(sending, NOW), Ok(false), "accepted stays accepted");
    db.record_payment_in_doubt(in_doubt, NOW).unwrap();
    assert_eq!(*db.payment_order(in_doubt).unwrap().state(), PaymentOrderState::Unknown);
    assert!(db.record_payment_in_doubt(in_doubt, NOW).is_err(), "only an order being sent");
    assert_eq!(db.confirm_payment_accepted(in_doubt, NOW), Ok(true));
    assert_eq!(db.confirm_payment_accepted(refused, NOW), Ok(true));
    assert!(db.payment_order(refused).unwrap().executed_despite().is_some(), "the user is warned");
    assert_eq!(db.confirm_payment_accepted(99, NOW), Err(PaymentOrderError::UnknownOrder(99)));
}

// -- The kinds of version 6 --------------------------------------------------

fn returned(reference: &str) -> PaymentOrderKind {
    PaymentOrderKind::DirectDebitReturn(ReturnedDebit {
        transaction: None,
        booked_on: d(2026, 11, 10),
        booked_time: None,
        bank_id: Some(reference.into()),
        transaction_code: None,
        mandate_reference: Some("MNDT-SECRET".into()),
        creditor_id: None,
        reason: Some("MD06".into()),
        details: BankExtras::default(),
    })
}

fn collective(payees: &[(&str, i64)]) -> PaymentOrderKind {
    let payment = |&(iban, minor): &(&str, i64)| CollectivePayment {
        payment: HeldPayment { payee_iban: iban.into(), amount: eur(minor), ..held_transfer("").payment },
        payee_verification: None,
        matched_transaction_id: None,
        extras: BankExtras::default(),
    };
    PaymentOrderKind::CollectiveTransfer {
        instant: false,
        single_bookings: true,
        payments: payees.iter().map(payment).collect(),
    }
}

fn other(connection_id: Option<u64>) -> PaymentOrderKind {
    PaymentOrderKind::Other(OtherOrder {
        number: OtherOrderKind::ExemptionOrderCreation.number(),
        connection_id,
        target: None,
        details: BankExtras::default(),
    })
}

/// A validated order of a kind no form enters yet.
fn order_of(kind: PaymentOrderKind) -> PaymentOrder {
    PaymentOrder { kind, ..checked(&draft()) }
}

/// Orders of `account_id` 0 with `kind`, as a login's are.
fn login_order(connection_id: Option<u64>) -> PaymentOrder {
    PaymentOrder { account_id: 0, payee_iban: String::new(), ..order_of(other(connection_id)) }
}

fn connection(db: &mut Database) -> u64 {
    let kind = crate::ConnectionKind::FinTsPinTan(crate::FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.invalid/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    db.add_bank_connection("Bank".into(), kind, crate::BackendId::new("fake").unwrap(), None)
}

/// Every kind, whether it pays someone, and whether it is a single transfer.
/// Wrong, and an order that moves no money could settle one that does.
#[test]
fn every_kind_says_whether_it_pays() {
    let held = || held_standing_order("S");
    let suspension = StandingOrderSuspension::Executions(1);
    let kinds = [
        (PaymentOrderKind::Transfer, true, true),
        (PaymentOrderKind::InstantTransfer, true, true),
        (PaymentOrderKind::InternalTransfer, true, true),
        (PaymentOrderKind::StandingOrder(schedule(None)), true, false),
        (
            PaymentOrderKind::StandingOrderChange { held: held(), schedule: schedule(None), effective: None },
            true,
            false,
        ),
        (PaymentOrderKind::ScheduledTransferChange { held: held_transfer("T") }, true, false),
        (collective(&[("DE02120300000000202051", 1)]), true, false),
        (PaymentOrderKind::StandingOrderSuspension { held: held(), suspension }, false, false),
        (PaymentOrderKind::StandingOrderDeletion { held: held(), effective: None }, false, false),
        (PaymentOrderKind::ScheduledTransferDeletion { held: held_transfer("T") }, false, false),
        (returned("D"), false, false),
        (other(Some(1)), false, false),
    ];
    for (kind, pays, is_transfer) in kinds {
        let order = order_of(kind);
        assert_eq!((order.pays(), order.is_transfer()), (pays, is_transfer), "{:?}", order.kind);
    }
}

#[test]
fn no_form_enters_the_new_kinds() {
    let everything = PaymentRules { instant_transfers: true, dated_transfers: true, ..rules() };
    for kind in [collective(&[]), returned("D"), other(Some(1))] {
        let entered = PaymentDraft { kind: kind.clone(), ..draft() };
        assert_eq!(validate(&entered, everything).unwrap_err(), [PaymentProblem::NotEntered], "{kind:?}");
        assert!(PaymentOrder::for_held_order(1, kind, TODAY, NOW).is_err());
    }
}

#[test]
fn only_an_order_for_an_existing_login_goes_without_an_account() {
    let mut db = database();
    let bank = connection(&mut db);
    let without_account = PaymentOrder { account_id: 0, ..checked(&draft()) };
    assert_eq!(db.add_payment_order(without_account, NOW), Err(PaymentOrderError::UnknownAccount(0)));
    assert_eq!(db.add_payment_order(login_order(None), NOW), Err(PaymentOrderError::UnknownConnection));
    let with_account = PaymentOrder { account_id: 1, ..login_order(None) };
    assert_eq!(db.add_payment_order(with_account, NOW), Err(PaymentOrderError::UnknownConnection));
    assert_eq!(db.add_payment_order(login_order(Some(bank + 1)), NOW), Err(PaymentOrderError::UnknownConnection));
    let id = db.add_payment_order(login_order(Some(bank)), NOW).unwrap();
    assert_eq!(db.payment_order(id).unwrap().login_connection(), Some(bank));
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

#[test]
fn a_logins_orders_stay_without_their_account_and_connection() {
    let mut db = database();
    let bank = connection(&mut db);
    let with_account = PaymentOrder { account_id: 1, ..login_order(Some(bank)) };
    let id = db.add_payment_order(with_account, NOW).unwrap();
    let transfer = db.add_payment_order(checked(&draft()), NOW).unwrap();
    assert_eq!(db.account_deletion(1).unwrap().payment_orders, 1, "only the transfer");

    assert!(db.remove_account(1));
    assert!(db.payment_order(transfer).is_none());
    let order = db.payment_order(id).unwrap();
    assert_eq!((order.account_id(), order.login_connection()), (0, Some(bank)));
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());

    db.remove_bank_connection(bank).unwrap();
    assert_eq!(db.payment_order(id).unwrap().login_connection(), None);
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

/// The other way round: the connection goes first, then the account.
#[test]
fn a_logins_orders_stay_when_their_connection_goes_first() {
    let mut db = database();
    let bank = connection(&mut db);
    let id = db.add_payment_order(PaymentOrder { account_id: 1, ..login_order(Some(bank)) }, NOW).unwrap();
    db.remove_bank_connection(bank).unwrap();
    assert_eq!(db.account_deletion(1).unwrap().payment_orders, 0);

    assert!(db.remove_account(1));

    let order = db.payment_order(id).expect("the record of what was ordered");
    assert_eq!((order.account_id(), order.login_connection()), (0, None));
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

/// Every payment of a collective order is compared; orders without a payee
/// resemble nothing.
#[test]
fn similar_orders_look_at_each_payment_and_never_at_an_empty_iban() {
    let (first, second) = ("DE02120300000000202051", "DE89370400440532013000");
    let mut db = database();
    let bank = connection(&mut db);
    let several = db.add_payment_order(order_of(collective(&[(second, 500), (first, 12_345)])), NOW).unwrap();
    db.add_payment_order(order_of(returned("D1")), NOW).unwrap();
    db.add_payment_order(login_order(Some(bank)), NOW).unwrap();
    let internal = db.add_payment_order(order_of(PaymentOrderKind::InternalTransfer), NOW).unwrap();

    let similar =
        |order: &PaymentOrder| db.similar_orders(order, NOW).into_iter().map(PaymentOrder::id).collect::<Vec<_>>();
    assert_eq!(similar(&checked(&draft())), [internal, several]);
    assert_eq!(similar(&checked(&PaymentDraft { payee_iban: second.into(), amount: eur(500), ..draft() })), [several]);
    assert_eq!(similar(&checked(&PaymentDraft { payee_iban: second.into(), ..draft() })), [0; 0], "its amount");
    assert_eq!(similar(&order_of(collective(&[(second, 500)]))), [several]);
    assert_eq!(similar(&order_of(collective(&[("", 0)]))), [0; 0]);
    assert_eq!(similar(&login_order(Some(bank))), [0; 0]);

    db.add_payment_order(order_of(collective(&[("", 500)])), NOW).unwrap();
    let nameless = order_of(collective(&[("", 500)]));
    assert!(db.similar_orders(&nameless, NOW).is_empty(), "two without an IBAN aren't the same");
}

/// A returned debit carries its creditor's reference: neither that nor the
/// booking of the debit is the order's.
#[test]
fn a_returned_debits_reference_is_not_the_orders_own() {
    let mut db = database();
    let sent = checked(&draft());
    let reference = sent.end_to_end_reference().to_owned();
    db.add_payment_order(sent, NOW).unwrap();
    let with_reference = |kind| PaymentOrder { end_to_end_reference: reference.clone(), ..order_of(kind) };
    assert!(db.is_reference_taken(&with_reference(PaymentOrderKind::InternalTransfer)));
    assert!(!db.is_reference_taken(&with_reference(returned("D1"))));

    let mut db = database();
    let id = db.add_payment_order(with_reference(returned("D1")), NOW).unwrap();
    db.record_payment_outcome(id, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    assert!(!db.is_reference_taken(&with_reference(PaymentOrderKind::Transfer)));
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), Reconciliation::default());
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Unknown);
}

#[test]
fn an_internal_transfer_gets_its_booking() {
    let mut db = database();
    let id = db.add_payment_order(order_of(PaymentOrderKind::InternalTransfer), NOW).unwrap();
    db.record_payment_outcome(id, outcome(PaymentOrderState::Unknown), NOW).unwrap();
    let reference = db.payment_order(id).unwrap().end_to_end_reference().to_owned();
    db.add_transaction(1, booking(Some(&reference), -12_345, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, NOW), matched(&[id]));
}

#[test]
fn removing_bookings_and_orders_minds_each_payment() {
    let mut db = database();
    let tx = db.add_transaction(1, booking(None, -500, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    let gone = db.add_transaction(1, booking(None, -700, d(2026, 11, 17), BookingStatus::Booked)).unwrap();
    let mut kind = collective(&[("DE89370400440532013000", 500), ("DE02120300000000202051", 700)]);
    let PaymentOrderKind::CollectiveTransfer { payments, .. } = &mut kind else { unreachable!() };
    (payments[0].matched_transaction_id, payments[1].matched_transaction_id) = (Some(tx), Some(gone));
    let id = db.add_payment_order(order_of(kind), NOW).unwrap();
    db.record_payment_outcome(id, outcome(PaymentOrderState::Accepted), NOW).unwrap();

    db.remove_transaction(gone).unwrap();
    assert_eq!(db.payment_order(id).unwrap().collective_matches().collect::<Vec<_>>(), [tx]);
    db.remove_payment_order(id).unwrap();
    assert_eq!(kept_payee(&db, tx)[..2], [Some("Hausverwaltung"), Some("DE89370400440532013000")]);
}

#[test]
fn debug_output_of_the_new_kinds_names_nobody() {
    let mut trusted = other(Some(1));
    let PaymentOrderKind::Other(entry) = &mut trusted else { unreachable!() };
    entry.target = Some("ENTRY-SECRET".into());
    for kind in [collective(&[("DE89370400440532013000", 500)]), returned("DEBIT-SECRET"), trusted] {
        let shown = format!("{kind:?}");
        for secret in ["SECRET", "DE89", "Hausverwaltung", "Miete", "KFX"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
    }
}
