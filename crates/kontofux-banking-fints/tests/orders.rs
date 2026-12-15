/* orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Transfers through the backend the way the app runs them: prepare,
//! review, submit, one operation each, the login's state kept by the app in
//! between, against the library's mock bank (never the network, never a
//! real bank).
//!
//! Money safety first: every point where an order can fail is tested for
//! what the app is told and what the bank executed. An order whose outcome
//! is open is never reported as failed or done, stays in the backend's
//! record until the app settles it, and is never sent twice.

mod support;

use std::time::Duration;

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::AccountRef;
use kontofux_banking::{
    Answer, BankErrorKind, Event, InstantStatus, OrderField, OrderRequest, PaymentKind, PaymentOutcome, PaymentRequest,
    PreparedOrder, Prompt, RequestProblem, Validate,
};
use kontofux_banking_fints::store::Checkpoints;
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{OrderRef, ReturnCode, SegmentId, Speed, Step, Transfer};
use kontofux_fints_testkit::bank::{
    At, Fault, InstantOutcome, MockBank, MockTanMethod, PayeeOutcome, Reshape, Sca, Scenario, Target, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::keys;
use kontofux_model::{Currency, DoubtReason, Money, PayeeVerification, TrackedStatus};

use crate::support::app::{answers, not_sent_kind, statuses, today, tracked, App};
use crate::support::{login, set_up_with};

fn transfer(order_ref: u64, kind: PaymentKind, purpose: &str) -> OrderRequest {
    OrderRequest::Transfer(PaymentRequest {
        order_ref,
        account: AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() },
        kind,
        payee_name: fixtures::PAYEE.into(),
        payee_iban: fixtures::PAYEE_IBAN.into(),
        payee_bic: None,
        amount: Money::from_minor(1_250, Currency::EUR),
        purpose: purpose.into(),
        end_to_end_reference: format!("KFX-TEST-{order_ref}"),
    })
}

fn standard(order_ref: u64) -> OrderRequest {
    transfer(order_ref, PaymentKind::Standard, "Rechnung 42")
}

/// A bank that executes transfers without a TAN.
fn exempt() -> Scenario {
    Scenario::new().sca(Transaction::CreditTransfer, Sca::Exempt)
}

// -- Prepare, review, submit ---------------------------------------------------

#[test]
fn a_transfer_is_reviewed_with_its_conversions_and_sent_exactly_as_reviewed() {
    let mut app = App::new(Scenario::new());
    let order = transfer(7, PaymentKind::Standard, "Miete März & Nebenkosten");
    let set_up = app.messages();

    let prepared = app.prepare(&order).unwrap();

    assert_eq!(prepared.summary.purpose, "Miete Maerz + Nebenkosten");
    let conversion = prepared.conversion(OrderField::Purpose).expect("the purpose is converted");
    assert_eq!(conversion.original, "Miete März & Nebenkosten");
    assert_eq!(prepared.summary.ordering_name, fixtures::HOLDER);
    assert_eq!(prepared.summary.account_iban.as_deref(), Some(fixtures::IBAN));
    assert_eq!(prepared.summary.end_to_end_reference.as_deref(), Some("KFX-TEST-7"));
    assert_eq!(prepared.summary.payee_bic, None);
    assert_eq!(prepared.check_describes(&order), Ok(()));
    assert_eq!(app.messages(), set_up, "preparing sends nothing");
    assert!(app.script.prompts().is_empty(), "and asks nothing");

    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(result.order_ref, 7);
    let executed = app.mock.ledger().executed().to_vec();
    let [sent] = executed.as_slice() else { panic!("{executed:?}") };
    assert_eq!(sent.transaction(), Transaction::CreditTransfer);
    let document = String::from_utf8_lossy(sent.document()).into_owned();
    assert!(document.contains("Miete Maerz + Nebenkosten"), "the purpose as reviewed: {document}");
    assert!(document.contains("KFX-TEST-7"), "with its end-to-end reference");
    assert!(!app.script.checkpoints().is_empty(), "the order's intent was stored before it left");
    assert_eq!(statuses(&app), [tracked(7, TrackedStatus::Accepted)]);
}

/// Regression: the recipe's own order reference wasn't held to the order,
/// so its intent could be recorded under another order's reference.
#[test]
fn a_recipe_prepared_for_another_order_is_not_sent() {
    let mut app = App::new(exempt());
    let prepared = app.prepare(&standard(7)).unwrap();
    let mut other = standard(7);
    let OrderRequest::Transfer(payment) = &mut other else { unreachable!() };
    payment.order_ref = 8;
    assert_eq!(prepared.check_describes(&other), Ok(()), "the two look the same");

    let result = app.submit(&other, &prepared, |script| answers(script, &[fixtures::PIN]));

    assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{:?}", result.outcome);
    assert_eq!(app.executed(), 0);
}

#[test]
fn an_accepted_order_leaves_the_record_once_the_app_settled_it() {
    let mut app = App::new(Scenario::new());
    assert_eq!(app.send(&standard(1)).outcome, PaymentOutcome::Accepted);

    // An operation that doesn't settle it reports it again.
    app.prepare(&standard(2)).unwrap();
    assert_eq!(statuses(&app), [tracked(1, TrackedStatus::Accepted)]);

    app.settle_all();
    app.prepare(&standard(2)).unwrap();
    assert!(app.tracked().is_empty());
    assert_eq!(app.executed(), 1);
}

#[test]
fn a_scheduled_transfer_is_sent_for_its_date_and_a_date_out_of_range_refused() {
    let mut app = App::new(Scenario::new());
    let date = today().add_days(5);

    let result = app.send(&transfer(3, PaymentKind::Scheduled(date), "Miete"));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().executed()[0].transaction(), Transaction::ScheduledTransfer);

    let refused = app.prepare(&transfer(4, PaymentKind::Scheduled(today().add_days(400)), "Miete")).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
    let Some(RequestProblem::ExecutionDateNotAllowed { earliest: Some(earliest), .. }) = refused.problem else {
        panic!("{refused:?}")
    };
    assert!(earliest > today(), "{earliest:?}");
    assert_eq!(app.executed(), 1);
}

#[test]
fn a_service_the_bank_doesnt_offer_is_refused_before_anything_is_sent() {
    let mut app = App::new(Scenario::new().not_offered(Transaction::InstantTransfer));
    let set_up = app.messages();

    let refused = app.prepare(&transfer(1, PaymentKind::Instant, "Pizza")).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::Unsupported);
    assert_eq!(app.messages(), set_up);
}

#[test]
fn a_reviewed_order_that_isnt_the_stored_one_is_never_sent() {
    let mut app = App::new(exempt());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    // What was reviewed doesn't describe the order the app sends.
    let mut other_amount = prepared.clone();
    other_amount.summary.amount = Money::from_minor(9_999, Currency::EUR);
    // The bytes are those of another order than what was reviewed.
    let other = app.prepare(&transfer(1, PaymentKind::Standard, "Anderer Zweck")).unwrap();
    let swapped = PreparedOrder { recipe: other.recipe, ..prepared.clone() };
    // The bytes send another end-to-end reference, or name the payee's
    // bank: nothing of them is trusted beyond what was reviewed.
    let OrderRequest::Transfer(payment) = &order else { unreachable!() };
    let renamed =
        OrderRequest::Transfer(PaymentRequest { end_to_end_reference: "KFX-OTHER".into(), ..payment.clone() });
    let other_reference = PreparedOrder { recipe: app.prepare(&renamed).unwrap().recipe, ..prepared.clone() };
    let with_bic = OrderRequest::Transfer(PaymentRequest { payee_bic: Some("BYLADEM1001".into()), ..payment.clone() });
    let with_bic = app.prepare(&with_bic).unwrap();
    assert_eq!(with_bic.summary.payee_bic.as_deref(), Some("BYLADEM1001"));
    let other_bic = PreparedOrder { recipe: with_bic.recipe, ..prepared.clone() };
    // Bytes nobody prepared.
    let damaged = PreparedOrder { recipe: b"not a prepared order".to_vec(), ..prepared.clone() };
    let set_up = app.messages();

    for (reviewed, kind) in [
        (other_amount, BankErrorKind::InvalidRequest),
        (swapped, BankErrorKind::InvalidRequest),
        (other_reference, BankErrorKind::InvalidRequest),
        (other_bic, BankErrorKind::InvalidRequest),
        (damaged, BankErrorKind::Stale),
    ] {
        let result = app.submit(&order, &reviewed, |script| answers(script, &[fixtures::PIN]));
        assert_eq!(not_sent_kind(&result), kind, "{reviewed:?}");
    }
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
    assert!(app.script.prompts().is_empty(), "not even the PIN was asked");
}

// -- Failure points ------------------------------------------------------------

#[test]
fn a_refused_checkpoint_sends_nothing() {
    let mut app = App::new(exempt());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.refuse_checkpoint();
    });

    assert_eq!(not_sent_kind(&result), BankErrorKind::NotSaved);
    assert_eq!(app.executed(), 0);
    assert_eq!(app.mock.ledger().submissions(Transaction::CreditTransfer), 0);
    assert!(app.tracked().is_empty(), "nothing in doubt");
}

#[test]
fn a_connection_lost_before_the_order_left_sends_nothing() {
    let lost = Fault::ConnectionLost(Delivery::NotSent);
    let mut app = App::new(exempt().fault(At::Transaction(Transaction::CreditTransfer), lost));

    let result = app.send(&standard(1));

    assert_eq!(not_sent_kind(&result), BankErrorKind::Network);
    assert_eq!(app.executed(), 0);
    assert!(app.tracked().is_empty());
}

#[test]
fn a_lost_answer_leaves_the_order_in_doubt_across_restarts_until_the_app_settles_it() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(Scenario::new().fault(At::Authorisation, lost));

    let result = app.send(&standard(5));

    assert_eq!(result.outcome, PaymentOutcome::Unknown, "never 'failed' or 'sent'");
    assert_eq!(app.executed(), 1, "the bank executed it; only the answer was lost");
    assert_eq!(statuses(&app), [tracked(5, TrackedStatus::InDoubt(DoubtReason::NoAnswer))]);

    // A restart: a new backend over the same state still knows it.
    app.prepare(&standard(6)).unwrap();
    assert_eq!(statuses(&app), [tracked(5, TrackedStatus::InDoubt(DoubtReason::NoAnswer))]);

    // The user checked the account; the app settles it.
    app.settle_all();
    app.prepare(&standard(6)).unwrap();
    assert!(app.tracked().is_empty());
    assert_eq!(app.mock.ledger().submissions(Transaction::CreditTransfer), 1, "never sent twice");
}

#[test]
fn an_order_cancelled_in_flight_is_in_doubt() {
    let cancelled = Fault::Cancelled(Delivery::Unknown);
    let mut app = App::new(exempt().fault(At::Transaction(Transaction::CreditTransfer), cancelled));

    let result = app.send(&standard(2));

    assert_eq!(result.outcome, PaymentOutcome::Unknown);
    assert_eq!(app.executed(), 1);
    assert_eq!(statuses(&app), [tracked(2, TrackedStatus::InDoubt(DoubtReason::Interrupted))]);
}

#[test]
fn an_order_cancelled_before_it_left_sends_nothing() {
    let cancelled = Fault::Cancelled(Delivery::NotSent);
    let mut app = App::new(exempt().fault(At::Transaction(Transaction::CreditTransfer), cancelled));

    let result = app.send(&standard(2));

    assert_eq!(result.outcome, PaymentOutcome::Cancelled);
    assert_eq!(app.executed(), 0);
    assert!(app.tracked().is_empty());
}

#[test]
fn declining_the_pin_or_the_tan_sends_nothing() {
    for secrets in [&[][..], &[fixtures::PIN][..]] {
        let mut app = App::new(Scenario::new());
        let order = standard(1);
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, secrets));

        assert_eq!(result.outcome, PaymentOutcome::Cancelled, "{secrets:?}");
        assert_eq!(app.executed(), 0);
        assert!(app.tracked().is_empty(), "nothing in doubt");
    }
}

#[test]
fn a_wrong_tan_is_the_banks_refusal() {
    let mut app = App::new(Scenario::new());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, "000000"]));

    assert!(matches!(result.outcome, PaymentOutcome::Rejected { .. }), "{result:?}");
    assert_eq!(app.executed(), 0);
    assert!(app.tracked().is_empty());
}

#[test]
fn a_wrong_pin_sends_nothing_and_is_reported() {
    let mut app = App::new(Scenario::new());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| answers(script, &["99999"]));

    assert_eq!(not_sent_kind(&result), BankErrorKind::BadCredentials);
    assert_eq!(app.executed(), 0);
    assert!(app.script.events().contains(&Event::PinChecked { login: login(), accepted: false }));
}

fn decoupled() -> MockTanMethod {
    MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0")
}

#[test]
fn an_approval_given_in_the_banks_app_sends_the_order() {
    let method = decoupled().approve_after_polls(1);
    let mut app = App::with_method(Scenario::new().tan_method(method), fixtures::decoupled_method());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.elapse();
        script.elapse();
    });

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.executed(), 1);
}

/// The checkpoints of an approved transfer that the bank approves after
/// `polls` status requests.
fn checkpoints_of_an_approval_after(polls: u32) -> usize {
    let method = decoupled().approve_after_polls(polls).max_polls(None).wait(Duration::ZERO);
    let mut app = App::with_method(Scenario::new().tan_method(method), fixtures::decoupled_method());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        for _ in 0..=polls {
            script.elapse();
        }
    });

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().status_requests(), polls + 1);
    app.script.checkpoints().len()
}

#[test]
fn a_long_approval_needs_no_checkpoint_per_status_request() {
    // More status requests than a request may have checkpoints
    // (`MAX_CHECKPOINTS`): the approval still completes.
    assert_eq!(checkpoints_of_an_approval_after(300), checkpoints_of_an_approval_after(1));
}

#[test]
fn status_requests_keep_a_minimum_interval_even_if_the_bank_asks_for_none() {
    let method = decoupled().approve_after_polls(2).max_polls(None).wait(Duration::ZERO);
    let mut app = App::with_method(Scenario::new().tan_method(method), fixtures::decoupled_method());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.answer(Answer::CheckNow);
        script.answer(Answer::CheckNow);
        script.answer(Answer::CheckNow);
    });

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    let pauses = app.script.pauses();
    assert_eq!(pauses.len(), 3, "{pauses:?}");
    assert!(pauses.iter().all(|pause| *pause >= Duration::from_millis(900)), "{pauses:?}");
}

#[test]
fn a_cancelled_approval_leaves_the_order_in_doubt() {
    let method = decoupled().approve_after_polls(100).max_polls(None);
    let mut app = App::with_method(Scenario::new().tan_method(method), fixtures::decoupled_method());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.answer(Answer::Cancel);
    });

    assert_eq!(result.outcome, PaymentOutcome::Unknown, "the user may have approved it all the same");
    assert_eq!(statuses(&app), [tracked(1, TrackedStatus::InDoubt(DoubtReason::ChallengeDropped))]);
    let prompts = app.script.prompts();
    assert!(prompts.iter().any(|prompt| matches!(prompt, Prompt::Decoupled(_))), "{prompts:?}");
}

#[test]
fn a_wrong_pin_in_the_approval_status_poll_leaves_the_order_in_doubt_and_drops_the_pin() {
    let hktan = Target::Segment(SegmentId::from_static("HKTAN"));
    let refused = [Reshape::Clear(hktan), Reshape::MessageCode(ReturnCode::PIN_INVALID)];
    let method = decoupled().approve_after_polls(1);
    let scenario = Scenario::new().tan_method(method).reshape(At::StatusRequest, refused);
    let mut app = App::with_method(scenario, fixtures::decoupled_method());
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.elapse();
        script.elapse();
    });

    assert_eq!(result.outcome, PaymentOutcome::Unknown, "a refused status request proves nothing");
    assert!(matches!(statuses(&app).as_slice(), [(Some(1), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
    let verdicts: Vec<bool> = app
        .script
        .events()
        .iter()
        .filter_map(|event| if let Event::PinChecked { accepted, .. } = event { Some(*accepted) } else { None })
        .collect();
    assert_eq!(verdicts.last(), Some(&false), "the app drops a remembered PIN: {verdicts:?}");
}

#[test]
fn a_payee_mismatch_the_user_declines_sends_nothing() {
    let mut app = App::new(Scenario::new().payee_check(PayeeOutcome::NoMatch));
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.answer(Answer::Cancel);
    });

    assert_eq!(result.outcome, PaymentOutcome::Cancelled);
    assert_eq!(result.payee_verification, Some(PayeeVerification::NoMatch), "the user is told why");
    assert!(!result.payee_warning_accepted);
    assert_eq!(app.executed(), 0);
    assert!(app.tracked().is_empty());
}

#[test]
fn a_payee_mismatch_the_user_accepts_is_sent_and_recorded() {
    let mut app = App::new(Scenario::new().payee_check(PayeeOutcome::NoMatch));
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.answer(Answer::Approved);
        answers(script, &[fixtures::TAN]);
    });

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(result.payee_verification, Some(PayeeVerification::NoMatch));
    assert!(result.payee_warning_accepted);
    let executed = app.mock.ledger().executed().to_vec();
    assert!(matches!(executed.as_slice(), [order] if order.payee_confirmed()), "{executed:?}");
}

#[test]
fn a_matching_payee_is_recorded_with_the_order() {
    let mut app = App::new(Scenario::new().payee_check(PayeeOutcome::Match));

    let result = app.send(&standard(1));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(result.payee_verification, Some(PayeeVerification::Match));
    assert!(!result.payee_warning_accepted);
}

/// What the bank needs to find the order when asked about it, and why it
/// couldn't check the payee.
#[test]
fn what_the_bank_says_about_an_order_comes_with_it() {
    let reason = "Empfängerbank nicht erreichbar";
    let check = PayeeOutcome::NotApplicable { reason: Some(reason.into()) };
    let mut app = App::new(Scenario::new().payee_check(check));
    let order = standard(1);
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.answer(Answer::Approved);
        answers(script, &[fixtures::TAN]);
    });

    assert_eq!(result.payee_verification, Some(PayeeVerification::NotPossible));
    assert_eq!(result.extras.text(keys::PAYEE_CHECK_TEXT), Some(reason));
    assert_eq!(result.extras.text(keys::ORDER_ID), None, "a bank gives a single transfer none");
    assert_eq!(result.validate(), Ok(()));

    let mut app = App::new(exempt());
    let result = app.send(&standard(2));
    assert!(result.extras.text(keys::PROCESSING_REFERENCE).is_some(), "{:?}", result.extras);
    let result = app.send(&transfer(3, PaymentKind::Instant, "Pizza"));
    assert!(result.extras.text(keys::ORDER_ID).is_some(), "{:?}", result.extras);
    assert_eq!(result.extras.get(keys::PAYMENT_STATUS), Some(7), "executed");
}

#[test]
fn a_full_record_refuses_new_orders_before_anything_is_sent() {
    let mut app = App::new(exempt());
    let waiting = standard(100);
    let prepared_early = app.prepare(&waiting).unwrap();
    for order_ref in 1..=32 {
        let order = standard(order_ref);
        let prepared = app.prepare(&order).unwrap();
        let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN]));
        assert_eq!(result.outcome, PaymentOutcome::Accepted, "order {order_ref}");
    }
    assert_eq!(app.tracked().len(), 32);

    let refused = app.prepare(&standard(33)).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::OrdersUnsettled);
    let result = app.submit(&waiting, &prepared_early, |script| answers(script, &[fixtures::PIN]));
    assert_eq!(not_sent_kind(&result), BankErrorKind::OrdersUnsettled);
    assert_eq!(app.executed(), 32, "nothing more was sent");

    app.settle_all();
    assert!(app.prepare(&standard(33)).is_ok(), "settled, the record has room again");
}

#[test]
fn a_leftover_approval_is_discarded_and_its_order_reported_in_doubt() {
    let method = decoupled().approve_after_polls(100).max_polls(None);
    let mock = MockBank::new(Scenario::new().tan_method(method));
    let state = set_up_with(&mock, fixtures::decoupled_method());
    // An operation that ended (crashed) while the approval was pending.
    let mut crashed = support::run(&mock, Some(state), Checkpoints::Available);
    let credentials = fixtures::credentials();
    let step = crashed.bank.login(&credentials).unwrap();
    support::finish(&mut crashed.bank, step);
    let account = crashed.bank.known_accounts()[0].clone();
    let order = Transfer::new(fixtures::PAYEE, fixtures::iban(fixtures::PAYEE_IBAN), fixtures::euros(1250))
        .reference(OrderRef::new("9").unwrap());
    let prepared = crashed.bank.prepare_transfer(&account, &order, Speed::Standard).unwrap();
    let Ok(Step::Challenge(_)) = crashed.bank.submit(&credentials, prepared) else { panic!("an approval") };
    let left = crashed.op.backend_state();
    drop(crashed);
    let mut app = App { mock, state: left, settled: Vec::new(), report: None, script: ScriptedInteraction::new() };

    app.prepare(&standard(10)).unwrap();

    assert_eq!(statuses(&app), [tracked(9, TrackedStatus::InDoubt(DoubtReason::ChallengeDropped))]);
}

#[test]
fn a_crash_before_the_app_stored_the_answer_never_loses_the_order() {
    // The app stored the response's state, but not the order's outcome:
    // the record tells it the bank accepted the order.
    let mut stored = App::new(exempt());
    stored.send(&standard(1));
    stored.prepare(&standard(2)).unwrap();
    assert_eq!(statuses(&stored), [tracked(1, TrackedStatus::Accepted)]);

    // The app stored only the state of the order's checkpoint: the order
    // is in doubt, never forgotten.
    let mut crashed = App::new(exempt());
    crashed.send(&standard(1));
    crashed.crash_before_the_response_was_stored();
    crashed.prepare(&standard(2)).unwrap();
    assert_eq!(statuses(&crashed), [tracked(1, TrackedStatus::InDoubt(DoubtReason::Interrupted))]);
    assert_eq!(crashed.executed(), 1);
}

// -- Instant transfers -----------------------------------------------------------

#[test]
fn an_instant_transfer_reports_when_the_money_arrived() {
    let pending = InstantOutcome::Pending { queries: 2 };
    let mut app = App::new(Scenario::new().instant_outcome(pending));

    let result = app.send(&transfer(1, PaymentKind::Instant, "Pizza"));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(result.instant_status, Some(InstantStatus::Executed));
    assert_eq!(app.mock.ledger().instant_status_queries(), 3);
    assert_eq!(app.mock.ledger().executed()[0].transaction(), Transaction::InstantTransfer);
}

#[test]
fn an_instant_transfer_still_in_process_is_asked_about_for_a_bounded_time() {
    let pending = InstantOutcome::Pending { queries: 1_000 };
    let mut app = App::new(Scenario::new().instant_outcome(pending));

    let result = app.send(&transfer(1, PaymentKind::Instant, "Pizza"));

    assert_eq!(result.outcome, PaymentOutcome::Accepted, "accepted; it just isn't final yet");
    assert_eq!(result.instant_status, Some(InstantStatus::InProcess));
    assert_eq!(app.mock.ledger().instant_status_queries(), 10);
}

#[test]
fn an_instant_transfer_executed_at_once_needs_no_status_query() {
    let mut app = App::new(Scenario::new());

    let result = app.send(&transfer(1, PaymentKind::Instant, "Pizza"));

    assert_eq!(result.instant_status, Some(InstantStatus::Executed));
    assert_eq!(app.mock.ledger().instant_status_queries(), 0);
}
