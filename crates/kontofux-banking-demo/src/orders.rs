/* orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Orders at the demo bank, in the same two steps as at a real one
//! (docs/architecture.md, "Payments"): [`prepare`] checks the order and
//! writes it for review; [`submit`] takes exactly what was reviewed, asks
//! for the PIN, checks the payee, has the order authorized and reports it
//! accepted. Nothing is sent and nothing is kept: the "bank" forgets the
//! order at once.
//!
//! The prepared order's recipe is the order itself, encoded: what comes
//! back for sending must be what this backend prepares for the order again
//! today, so a changed recipe, a changed order or a date that has passed
//! since the review is never "sent".

use std::time::Duration;

use kontofux_banking::types::ConnectionRef;
use kontofux_banking::{
    BankError, BankErrorKind, DecoupledPrompt, Event, InstantStatus, Operation, OrderKind, OrderRequest, OrderResult,
    OrderSummary, PayeeCheck, PayeeVerificationPrompt, PaymentKind, PaymentOutcome, PaymentRequest, PreparedOrder,
    Progress, RequestProblem, StandingOrderRequest, TanChallenge, TanPrompt,
};
use kontofux_model::extras::keys;
use kontofux_model::offline_demo::{self, DemoAccount, ACCOUNTS};
use kontofux_model::sepa::{self, ScheduleError, MAX_SCHEDULE_DAYS};
use kontofux_model::{
    BankExtras, Currency, Date, ExemptionChange, HeldPayment, HeldStandingOrder, Money, StandingOrderSchedule,
    TrustedPayeeOrder,
};

use crate::{demo_account, log_in, payee, returnable_debits, serves, standing_orders, CHANGEABLE_PARTS};

/// From this amount on an order is approved on "another device"
/// (decoupled) instead of with a TAN: 1,000.00 €.
pub const APPROVAL_FROM: Money = Money::from_minor(100_000, Currency::EUR);
/// What the demo bank charges for returning a direct debit: 0.35 €.
pub const RETURN_PRICE: Money = Money::from_minor(35, Currency::EUR);
/// The TAN the demo bank refuses, to try a refused order.
pub const REFUSED_TAN: &str = "000000";
/// How long the approval on "another device" takes.
const APPROVAL_TIME: Duration = Duration::from_secs(3);
/// What a recipe starts with: this backend's, in this form.
const RECIPE_TAG: &[u8] = b"kontofux-demo/1\0";

/// Checks `order` and writes it as it would be sent. Offline: asks
/// nothing.
///
/// # Errors
///
/// The order isn't for the demo connection or one of its accounts
/// ([`BankErrorKind::NotFound`], also for a held order the bank doesn't
/// list), or its date or schedule breaks the SEPA rules
/// ([`BankErrorKind::InvalidRequest`] with the problem).
pub fn prepare(today: Date, connection: &ConnectionRef, order: &OrderRequest) -> Result<PreparedOrder, BankError> {
    serves(connection)?;
    let account = order.account().map(demo_account).transpose()?;
    match (order, account) {
        (OrderRequest::TrustedPayee { order, .. }, _) => check_trusted(order)?,
        (OrderRequest::Exemption { order, listed_times, .. }, _) => check_exemption(order, *listed_times, today)?,
        (_, Some(account)) => check(order, account, today)?,
        (_, None) => return Err(BankError::new(BankErrorKind::NotFound, "an order without its account")),
    }
    let payment = payment_of(order);
    let mut recipe = RECIPE_TAG.to_vec();
    recipe.extend(
        postcard::to_allocvec(order)
            .map_err(|e| BankError::new(BankErrorKind::Backend, format!("can't write the order: {e}")))?,
    );
    let prepared = PreparedOrder {
        summary: OrderSummary {
            kind: order.kind(),
            account_iban: order.account().and_then(|account| account.iban.clone()),
            ordering_name: account.map(|account| account.owner.into()).unwrap_or_default(),
            payee_name: payment.payee_name,
            payee_iban: payment.payee_iban,
            payee_bic: payment.payee_bic,
            amount: payment.amount,
            purpose: payment.purpose,
            end_to_end_reference: payment.end_to_end_reference,
            price: matches!(order, OrderRequest::ReturnDebit { .. }).then_some(RETURN_PRICE),
        },
        conversions: Vec::new(),
        recipe,
    };
    prepared
        .check_describes(order)
        .map_err(|what| BankError::new(BankErrorKind::Backend, format!("the prepared order doesn't keep {what}")))?;
    Ok(prepared)
}

/// "Sends" the order the user reviewed: every outcome is known, so it
/// always comes back as a result.
pub fn submit(
    today: Date,
    op: &Operation,
    connection: &ConnectionRef,
    order: &OrderRequest,
    prepared: &PreparedOrder,
) -> OrderResult {
    let result = |outcome, payee_verification| OrderResult {
        order_ref: order.order_ref(),
        outcome,
        payee_verification,
        payee_warning_accepted: false,
        instant_status: None,
        extras: BankExtras::default(),
    };
    match prepare(today, connection, order) {
        Ok(expected) if expected == *prepared => {}
        Ok(_) => {
            let stale = BankError::new(BankErrorKind::Stale, "the order isn't the one reviewed; review it again");
            return result(PaymentOutcome::NotSent(stale), None);
        }
        Err(error) => return result(PaymentOutcome::NotSent(error), None),
    }
    op.emit(Event::Progress(Progress::LoggingIn));
    if log_in(op).is_err() {
        return result(PaymentOutcome::Cancelled, None);
    }
    if let Some(list) = order.compared_list() {
        op.emit(Event::Progress(list));
        match authorize_list(op) {
            Ok(()) => {}
            Err(error) if error.kind == BankErrorKind::Cancelled => return result(PaymentOutcome::Cancelled, None),
            Err(error) => return result(PaymentOutcome::NotSent(error), None),
        }
    }
    op.emit(Event::Progress(Progress::Order));

    let payment = payment_of(order);
    let internal = order.kind() == OrderKind::Transfer(PaymentKind::Internal);
    let (verification, shown) = if order.kind().sends_payment() && !internal {
        let verification = payee::verify(&payment.payee_iban, &payment.payee_name);
        let check = PayeeCheck { result: Some(verification.clone()), detail: String::new() };
        match payee::notice(&verification) {
            None => (Some(verification), Some(check)),
            Some(bank_message) => {
                if op.confirm_payee(PayeeVerificationPrompt { bank_message, check }).is_err() {
                    return result(PaymentOutcome::Cancelled, Some(verification));
                }
                (Some(verification), None)
            }
        }
    } else {
        (None, None)
    };

    let authorized = if internal {
        // As at many banks: between the user's own accounts without a TAN.
        Authorization::Given
    } else if payment.amount.minor() >= APPROVAL_FROM.minor() {
        approve(op, shown)
    } else {
        enter_tan(op, shown)
    };
    let outcome = match authorized {
        Authorization::Given => PaymentOutcome::Accepted,
        Authorization::Refused(reason) => PaymentOutcome::Rejected { reason: Some(reason.into()), over_tan: true },
        Authorization::Declined => PaymentOutcome::Cancelled,
    };
    log::info!("offline demo bank: order {}; nothing was sent", outcome_name(&outcome));
    let instant = matches!(order, OrderRequest::Transfer(PaymentRequest { kind: PaymentKind::Instant, .. }));
    let accepted = outcome == PaymentOutcome::Accepted;
    OrderResult {
        instant_status: (instant && accepted).then_some(InstantStatus::Executed),
        extras: if accepted { references(order) } else { BankExtras::default() },
        ..result(outcome, verification)
    }
}

/// What a bank says about an order it accepts: a reference of a single
/// transfer, an identification of everything else.
fn references(order: &OrderRequest) -> BankExtras {
    let reference = format!("DEMO-{:06}", order.order_ref());
    let mut extras = BankExtras::builder();
    match order {
        OrderRequest::Transfer(PaymentRequest { kind: PaymentKind::Standard | PaymentKind::Internal, .. }) => {
            extras.text(keys::PROCESSING_REFERENCE, &*reference)
        }
        OrderRequest::Transfer(PaymentRequest { kind: PaymentKind::Instant, .. }) => {
            // Executed.
            extras.text(keys::ORDER_ID, &*reference).put(keys::PAYMENT_STATUS, 7)
        }
        _ => extras.text(keys::ORDER_ID, &*reference),
    };
    extras.build()
}

/// What became of the authorization.
enum Authorization {
    Given,
    /// The bank refused it, with its reason.
    Refused(&'static str),
    /// The user didn't authorize the order.
    Declined,
}

/// Asks for a TAN: any six digits but [`REFUSED_TAN`].
fn enter_tan(op: &Operation, payee_check: Option<PayeeCheck>) -> Authorization {
    let prompt = TanPrompt {
        text: format!("Demo bank (offline): enter any six digits; {REFUSED_TAN} is refused."),
        challenge: TanChallenge::Text,
        medium: None,
        payee_check,
        min_len: 6,
        max_len: 6,
        numeric: true,
        skippable: false,
    };
    match op.ask_tan(prompt) {
        Ok(tan) if tan.expose() == REFUSED_TAN => {
            Authorization::Refused("Demo bank (offline): the TAN was refused. Nothing was sent.")
        }
        Ok(_) => Authorization::Given,
        Err(_) => Authorization::Declined,
    }
}

/// Waits for the approval on "another device", which arrives by itself
/// after [`APPROVAL_TIME`] (or as soon as the user says it was given).
fn approve(op: &Operation, payee_check: Option<PayeeCheck>) -> Authorization {
    let prompt = DecoupledPrompt {
        text: "Demo bank (offline): the approval arrives by itself in a few seconds.".into(),
        polls_left: None,
        automatic: true,
        retry: false,
        payee_check,
        skippable: false,
    };
    let Ok(mut approval) = op.await_approval(prompt) else {
        return Authorization::Declined;
    };
    match approval.wait(APPROVAL_TIME) {
        Ok(_) => Authorization::Given,
        Err(_) => Authorization::Declined,
    }
}

/// The outcome's name for the log (no reasons, no order data).
fn outcome_name(outcome: &PaymentOutcome) -> &'static str {
    match outcome {
        PaymentOutcome::Accepted => "accepted",
        PaymentOutcome::Rejected { .. } => "refused",
        PaymentOutcome::NotSent(_) => "not sent",
        PaymentOutcome::Cancelled => "cancelled",
        PaymentOutcome::Unknown => "unknown",
    }
}

/// What `order` pays: written by the user, or as the bank holds it.
fn payment_of(order: &OrderRequest) -> HeldPayment {
    let requested = |payment: &PaymentRequest| HeldPayment {
        payee_name: payment.payee_name.clone(),
        payee_iban: payment.payee_iban.clone(),
        payee_bic: payment.payee_bic.clone(),
        amount: payment.amount,
        purpose: payment.purpose.clone(),
        end_to_end_reference: Some(payment.end_to_end_reference.clone()),
    };
    let standing = |order: &StandingOrderRequest| HeldPayment {
        payee_name: order.payee_name.clone(),
        payee_iban: order.payee_iban.clone(),
        payee_bic: order.payee_bic.clone(),
        amount: order.amount,
        purpose: order.purpose.clone(),
        end_to_end_reference: Some(order.end_to_end_reference.clone()),
    };
    match order {
        OrderRequest::Transfer(payment) | OrderRequest::ChangeScheduled { order: payment, .. } => requested(payment),
        OrderRequest::StandingOrder(order) | OrderRequest::ChangeStandingOrder { order, .. } => standing(order),
        OrderRequest::SuspendStandingOrder { held, .. } | OrderRequest::DeleteStandingOrder { held, .. } => {
            held.payment.clone()
        }
        OrderRequest::DeleteScheduled { held, .. } => held.payment.clone(),
        OrderRequest::ReturnDebit { payment, .. } => payment.clone(),
        OrderRequest::TrustedPayee { order, .. } => trusted_payee(order),
        OrderRequest::Exemption { order, .. } => HeldPayment {
            payee_name: String::new(),
            payee_iban: String::new(),
            payee_bic: None,
            amount: order.amount(),
            purpose: String::new(),
            end_to_end_reference: None,
        },
    }
}

/// The payee `order` is about, paid nothing.
fn trusted_payee(order: &TrustedPayeeOrder) -> HeldPayment {
    let (payee_name, payee_iban, payee_bic) = match order.clone() {
        TrustedPayeeOrder::Add(to) | TrustedPayeeOrder::Change { details: to, .. } => (to.name, to.iban, to.bic),
        TrustedPayeeOrder::Remove(entry) => (entry.name.unwrap_or_default(), entry.iban.unwrap_or_default(), entry.bic),
    };
    HeldPayment {
        payee_name,
        payee_iban,
        payee_bic,
        amount: Money::zero(Currency::EUR),
        purpose: String::new(),
        end_to_end_reference: None,
    }
}

/// The demo bank's rules for an order on the payees the login trusts.
fn check_trusted(order: &TrustedPayeeOrder) -> Result<(), BankError> {
    if order.entry().is_some_and(|entry| !offline_demo::trusted_payees().contains(entry)) {
        return Err(BankError::new(BankErrorKind::NotFound, "the demo bank lists no such trusted payee"));
    }
    if let TrustedPayeeOrder::Change { entry, details } = order {
        if !CHANGEABLE_PARTS.allow(entry.changed_to(details)) {
            return Err(BankError::unsupported("changing this part of a trusted payee"));
        }
    }
    Ok(())
}

/// The demo bank's rules for an order on the exemption orders.
fn check_exemption(order: &ExemptionChange, listed_times: u32, today: Date) -> Result<(), BankError> {
    let Some(held) = order.held() else { return Ok(()) };
    let listed = offline_demo::exemption_orders(today);
    let unchanged = listed.iter().any(|entry| entry.is_still(held));
    if !unchanged || kontofux_model::listed_times(&listed, held) != listed_times {
        return Err(BankError::new(BankErrorKind::NotFound, "the demo bank lists no such exemption order"));
    }
    Ok(())
}

/// Asks for the TAN of a list of the login.
pub(crate) fn authorize_list(op: &Operation) -> Result<(), BankError> {
    match enter_tan(op, None) {
        Authorization::Given => Ok(()),
        Authorization::Refused(reason) => {
            Err(BankError::new(BankErrorKind::TanRefused, "the TAN was refused").with_bank_message(reason))
        }
        Authorization::Declined => Err(BankError::cancelled()),
    }
}

/// The demo bank's rules for `order` from `account`.
fn check(order: &OrderRequest, account: &DemoAccount, today: Date) -> Result<(), BankError> {
    match order {
        OrderRequest::Transfer(payment) => match payment.kind {
            PaymentKind::Standard | PaymentKind::Instant => Ok(()),
            PaymentKind::Scheduled(date) => execution_date(date, today),
            PaymentKind::Internal => {
                ACCOUNTS.iter().any(|own| own.iban == payment.payee_iban).then_some(()).ok_or_else(|| {
                    BankError::invalid_request(RequestProblem::NotAnInternalRecipient, "not a demo account")
                })
            }
        },
        OrderRequest::StandingOrder(order) => schedule(&order.schedule, today, true),
        OrderRequest::ChangeStandingOrder { held, order, .. } => {
            listed(held, account, today)?;
            schedule(&order.schedule, today, false)
        }
        OrderRequest::SuspendStandingOrder { held, .. } | OrderRequest::DeleteStandingOrder { held, .. } => {
            listed(held, account, today)
        }
        OrderRequest::ChangeScheduled { .. } | OrderRequest::DeleteScheduled { .. } => {
            Err(BankError::new(BankErrorKind::NotFound, "the demo bank holds no transfers on a later date"))
        }
        OrderRequest::ReturnDebit { payment, details, .. } => returnable_debits(account, today)
            .iter()
            .any(|listed| listed.check_returnable().is_ok() && listed.payment == *payment && listed.details == *details)
            .then_some(())
            .ok_or_else(|| BankError::new(BankErrorKind::NotFound, "the demo bank lists no such direct debit")),
        OrderRequest::TrustedPayee { order, .. } => check_trusted(order),
        OrderRequest::Exemption { order, listed_times, .. } => check_exemption(order, *listed_times, today),
    }
}

/// `held` is a standing order the bank lists for `account`.
fn listed(held: &HeldStandingOrder, account: &DemoAccount, today: Date) -> Result<(), BankError> {
    standing_orders(account, today)
        .iter()
        .any(|listed| listed.backend_ref.as_deref() == Some(held.backend_ref.as_str()))
        .then_some(())
        .ok_or_else(|| BankError::new(BankErrorKind::NotFound, "the demo bank holds no such standing order"))
}

/// The dates a payment may be executed on, from `today`.
fn date_problem(today: Date) -> RequestProblem {
    RequestProblem::ExecutionDateNotAllowed {
        earliest: Some(today.add_days(1)),
        latest: Some(today.add_days(MAX_SCHEDULE_DAYS)),
    }
}

fn execution_date(date: Date, today: Date) -> Result<(), BankError> {
    sepa::validate_execution_date(date, today)
        .map(drop)
        .map_err(|_| BankError::invalid_request(date_problem(today), "the execution date"))
}

fn schedule(schedule: &StandingOrderSchedule, today: Date, is_new: bool) -> Result<(), BankError> {
    sepa::validate_schedule(schedule, today, is_new).map_err(|error| match error {
        ScheduleError::Cycle | ScheduleError::ExecutionDay => {
            BankError::invalid_request(RequestProblem::ScheduleNotOffered, "the schedule")
        }
        ScheduleError::MissingFirstExecution | ScheduleError::FirstExecution(_) | ScheduleError::LastExecution(_) => {
            BankError::invalid_request(date_problem(today), "the schedule's dates")
        }
    })
}

#[cfg(test)]
mod tests {
    use kontofux_banking::testing::ScriptedInteraction;
    use kontofux_banking::{Answer, Prompt, Secret};
    use kontofux_model::{PayeeVerification, StandingOrderPeriod};

    use super::*;
    use crate::tests::{account, connection, operation, pin, today};

    fn transfer(name: &str, iban: &str, euros: i64, kind: PaymentKind) -> OrderRequest {
        OrderRequest::Transfer(PaymentRequest {
            order_ref: 7,
            account: account(0),
            kind,
            payee_name: name.into(),
            payee_iban: iban.into(),
            payee_bic: None,
            amount: Money::from_minor(euros * 100, Currency::EUR),
            purpose: "Demo".into(),
            end_to_end_reference: "KFX-1".into(),
        })
    }

    fn to_erika(euros: i64) -> OrderRequest {
        transfer("Erika Mustermann", "DE53123456780000004300", euros, PaymentKind::Standard)
    }

    fn tan(digits: &str) -> Answer {
        Answer::Secret(Secret::new(digits.into()))
    }

    /// Prepares and submits `order` with the scripted user; the result and
    /// the prompts shown.
    fn send(order: &OrderRequest, script: &ScriptedInteraction) -> (OrderResult, Vec<Prompt>) {
        let prepared = prepare(today(), &connection(), order).unwrap();
        let result = submit(today(), &operation(script), &connection(), order, &prepared);
        (result, script.prompts())
    }

    #[test]
    fn a_transfer_to_a_matching_payee_needs_the_pin_and_a_tan() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan("123456"));

        let (result, prompts) = send(&to_erika(50), &script);

        assert_eq!(result.outcome, PaymentOutcome::Accepted);
        assert_eq!(result.payee_verification, Some(PayeeVerification::Match));
        assert_eq!((result.order_ref, result.instant_status), (7, None));
        let [Prompt::Secret(_), Prompt::Tan(tan)] = &prompts[..] else { panic!("{prompts:?}") };
        assert_eq!((tan.min_len, tan.max_len, tan.numeric), (6, 6, true));
        assert_eq!(tan.payee_check.as_ref().and_then(|check| check.result.clone()), Some(PayeeVerification::Match));
    }

    #[test]
    fn a_close_match_is_sent_only_once_the_user_insists() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(Answer::Approved);
        script.answer(tan("654321"));
        let order = transfer("Erika Musterman", "DE53123456780000004300", 20, PaymentKind::Standard);

        let (result, prompts) = send(&order, &script);

        assert_eq!(result.outcome, PaymentOutcome::Accepted);
        let suggested = PayeeVerification::CloseMatch { suggested_name: Some("Erika Mustermann".into()) };
        assert_eq!(result.payee_verification, Some(suggested.clone()));
        let [Prompt::Secret(_), Prompt::PayeeVerification(warning), Prompt::Tan(tan)] = &prompts[..] else {
            panic!("{prompts:?}")
        };
        assert_eq!(warning.check.result, Some(suggested));
        assert!(!warning.bank_message.is_empty());
        assert_eq!(tan.payee_check, None, "confirmed already");
    }

    #[test]
    fn declining_the_payee_warning_sends_nothing() {
        for (name, iban, expected) in [
            ("Max Mustermann", "DE53123456780000004300", PayeeVerification::NoMatch),
            ("Erika Mustermann", "DE89370400440532013000", PayeeVerification::NotPossible),
        ] {
            let script = ScriptedInteraction::new();
            script.answer(pin());
            script.answer(Answer::Cancel);

            let (result, prompts) = send(&transfer(name, iban, 20, PaymentKind::Standard), &script);

            assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Cancelled, Some(expected)));
            assert_eq!(prompts.len(), 2, "no TAN asked: {prompts:?}");
        }
    }

    #[test]
    fn the_refused_tan_refuses_the_order_and_declining_cancels_it() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan(REFUSED_TAN));
        let (result, _) = send(&to_erika(20), &script);
        assert!(matches!(result.outcome, PaymentOutcome::Rejected { reason: Some(_), over_tan: true }), "{result:?}");

        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(Answer::Cancel);
        assert_eq!(send(&to_erika(20), &script).0.outcome, PaymentOutcome::Cancelled);

        let script = ScriptedInteraction::new();
        script.answer(Answer::Cancel);
        let (result, prompts) = send(&to_erika(20), &script);
        assert_eq!((result.outcome, result.payee_verification, prompts.len()), (PaymentOutcome::Cancelled, None, 1));
    }

    #[test]
    fn a_large_amount_is_approved_on_another_device() {
        // The time passes (the prompt is closed when the approval
        // arrives), or the user says it was given.
        for (answer, closed) in [(None, 1), (Some(Answer::CheckNow), 0)] {
            let script = ScriptedInteraction::new();
            script.answer(pin());
            match answer {
                Some(answer) => script.answer(answer),
                None => script.elapse(),
            }

            let (result, prompts) = send(&to_erika(1_000), &script);

            assert_eq!(result.outcome, PaymentOutcome::Accepted);
            let [Prompt::Secret(_), Prompt::Decoupled(approval)] = &prompts[..] else { panic!("{prompts:?}") };
            assert!(approval.automatic && approval.payee_check.is_some());
            assert_eq!(script.closed_prompts(), closed);
        }
    }

    #[test]
    fn giving_up_the_approval_cancels_the_order() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(Answer::Cancel);
        assert_eq!(send(&to_erika(2_500), &script).0.outcome, PaymentOutcome::Cancelled);
    }

    #[test]
    fn an_accepted_instant_transfer_has_arrived() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan("111111"));
        let order = transfer("Erika Mustermann", "DE53123456780000004300", 5, PaymentKind::Instant);
        let result = send(&order, &script).0;
        assert_eq!(result.instant_status, Some(InstantStatus::Executed));
        assert!(result.extras.text(keys::ORDER_ID).is_some(), "{:?}", result.extras);
        assert_eq!(kontofux_banking::Validate::validate(&result), Ok(()));
    }

    #[test]
    fn an_internal_transfer_goes_to_a_demo_account_without_a_check_or_a_tan() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        let own = transfer(ACCOUNTS[1].owner, ACCOUNTS[1].iban, 2_000, PaymentKind::Internal);
        let (result, prompts) = send(&own, &script);
        assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
        assert_eq!(prompts.len(), 1, "only the PIN: {prompts:?}");

        let other = transfer("Erika Mustermann", "DE53123456780000004300", 5, PaymentKind::Internal);
        let refused = prepare(today(), &connection(), &other).unwrap_err();
        assert_eq!(refused.problem, Some(RequestProblem::NotAnInternalRecipient));
    }

    #[test]
    fn only_what_was_reviewed_is_sent() {
        let order = to_erika(20);
        let prepared = prepare(today(), &connection(), &order).unwrap();
        let mut tampered = prepared.clone();
        *tampered.recipe.last_mut().unwrap() ^= 1;
        let other = prepare(today(), &connection(), &to_erika(21)).unwrap();
        // Due tomorrow when it was reviewed yesterday: today it is too late.
        let scheduled = transfer("Erika Mustermann", "DE53123456780000004300", 5, PaymentKind::Scheduled(today()));
        let reviewed_yesterday = prepare(today().add_days(-1), &connection(), &scheduled).unwrap();

        for (order, prepared) in [(&order, &tampered), (&order, &other), (&scheduled, &reviewed_yesterday)] {
            let script = ScriptedInteraction::new();
            let result = submit(today(), &operation(&script), &connection(), order, prepared);
            assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{result:?}");
            assert!(script.prompts().is_empty(), "nothing asked");
        }
        let elsewhere = ConnectionRef { backend_ref: Some("other".into()), ..connection() };
        let result = submit(today(), &operation(&ScriptedInteraction::new()), &elsewhere, &order, &prepared);
        let PaymentOutcome::NotSent(error) = result.outcome else { panic!("{result:?}") };
        assert_eq!(error.kind, BankErrorKind::NotFound);
    }

    fn tomorrow() -> Date {
        today().add_days(1)
    }

    #[test]
    fn the_prepared_order_is_what_will_be_sent() {
        let order = to_erika(20);
        let prepared = prepare(today(), &connection(), &order).unwrap();
        assert_eq!(prepared.check_describes(&order), Ok(()));
        assert!(prepared.conversions.is_empty());
        assert_eq!(prepared.summary.ordering_name, "Alex Example");
        assert_eq!(prepared.summary.account_iban.as_deref(), Some(kontofux_model::offline_demo::ACCOUNTS[0].iban));
    }

    #[test]
    fn dates_and_accounts_are_checked_before_review() {
        let scheduled = |date| transfer("Erika Mustermann", "DE53123456780000004300", 5, PaymentKind::Scheduled(date));
        assert!(prepare(today(), &connection(), &scheduled(tomorrow())).is_ok());
        for date in [today(), today().add_days(MAX_SCHEDULE_DAYS + 1)] {
            let error = prepare(today(), &connection(), &scheduled(date)).unwrap_err();
            assert_eq!(error.problem, Some(date_problem(today())), "{date:?}");
        }
        let OrderRequest::Transfer(mut payment) = to_erika(5) else { unreachable!() };
        payment.account.iban = Some("DE53123456780000004300".into());
        let error = prepare(today(), &connection(), &OrderRequest::Transfer(payment)).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::NotFound, "not an account of the demo login");
    }

    fn rent_standing_order(first: Option<Date>) -> StandingOrderRequest {
        StandingOrderRequest {
            order_ref: 8,
            account: account(0),
            payee_name: "Hausverwaltung Schmidt".into(),
            payee_iban: "DE70500105170000000002".into(),
            payee_bic: None,
            amount: Money::from_minor(95_000, Currency::EUR),
            purpose: "Miete".into(),
            end_to_end_reference: "KFX-1".into(),
            schedule: StandingOrderSchedule {
                period: StandingOrderPeriod::Monthly,
                cycle: 1,
                execution_day: 3,
                first_execution: first,
                last_execution: None,
            },
        }
    }

    #[test]
    fn standing_orders_are_checked_and_held_ones_must_be_listed() {
        let new = OrderRequest::StandingOrder(rent_standing_order(Date::new(2027, 1, 3)));
        assert!(prepare(today(), &connection(), &new).is_ok());
        let wrong_day = OrderRequest::StandingOrder(rent_standing_order(Date::new(2027, 1, 4)));
        assert_eq!(prepare(today(), &connection(), &wrong_day).unwrap_err().kind, BankErrorKind::InvalidRequest);

        let listed = standing_orders(&kontofux_model::offline_demo::ACCOUNTS[0], today()).remove(0);
        let delete =
            |held| OrderRequest::DeleteStandingOrder { order_ref: 9, account: account(0), held, effective: None };
        assert!(prepare(today(), &connection(), &delete(listed.held().unwrap())).is_ok());
        let unknown = HeldStandingOrder { backend_ref: "gone".into(), ..listed.held().unwrap() };
        assert_eq!(prepare(today(), &connection(), &delete(unknown)).unwrap_err().kind, BankErrorKind::NotFound);
    }

    #[test]
    fn a_listed_debit_is_returned_with_a_tan_and_no_payee_check() {
        let debits = returnable_debits(&kontofux_model::offline_demo::ACCOUNTS[0], today());
        let return_of = |debit: &kontofux_model::ReturnableDebit| OrderRequest::ReturnDebit {
            order_ref: 9,
            account: account(0),
            payment: debit.payment.clone(),
            details: debit.details.clone(),
            reason: kontofux_model::ReturnReason::Disputed,
        };
        let order = return_of(&debits[0]);
        assert_eq!(prepare(today(), &connection(), &order).unwrap().summary.price, Some(RETURN_PRICE));
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan("222222"));
        let (result, prompts) = send(&order, &script);
        assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
        assert!(matches!(&prompts[..], [Prompt::Secret(_), Prompt::Tan(tan)] if tan.payee_check.is_none()));

        let returned = debits.iter().find(|debit| debit.returned).unwrap();
        let mut other = debits[0].clone();
        other.payment.amount = Money::from_minor(1, Currency::EUR);
        for debit in [returned, &other] {
            let refused = prepare(today(), &connection(), &return_of(debit)).unwrap_err();
            assert_eq!(refused.kind, BankErrorKind::NotFound);
        }
    }

    #[test]
    fn trusted_payees_are_added_changed_and_removed() {
        let [landlord, bare] = offline_demo::trusted_payees();
        let order = |order| OrderRequest::TrustedPayee { order_ref: 9, order };
        let details = |entry_name: &str| kontofux_model::TrustedPayeeDetails {
            entry_name: entry_name.into(),
            name: landlord.name.clone().unwrap(),
            iban: landlord.iban.clone().unwrap(),
            bic: None,
        };
        let change = |entry: &kontofux_model::TrustedPayee, entry_name| {
            order(TrustedPayeeOrder::Change { entry: entry.clone(), details: details(entry_name) })
        };
        for (order, tans) in [
            (order(TrustedPayeeOrder::Add(details("Wohnung"))), 1),
            (change(&landlord, "Wohnung"), 2),
            (order(TrustedPayeeOrder::Remove(bare.clone())), 2),
        ] {
            let script = ScriptedInteraction::new();
            script.answer(pin());
            (0..tans).for_each(|_| script.answer(tan("222222")));
            let (result, prompts) = send(&order, &script);
            assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
            assert_eq!(prompts.len(), 1 + tans, "the list wants its own TAN");
        }
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan(REFUSED_TAN));
        let (result, _) = send(&order(TrustedPayeeOrder::Remove(landlord.clone())), &script);
        assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{result:?}");

        let refused = |order: &OrderRequest| prepare(today(), &connection(), order).unwrap_err().kind;
        assert_eq!(refused(&change(&bare, "Wohnung")), BankErrorKind::Unsupported, "the account can't be changed");
        let unknown = kontofux_model::TrustedPayee { id: "2".into(), ..landlord.clone() };
        assert_eq!(refused(&order(TrustedPayeeOrder::Remove(unknown))), BankErrorKind::NotFound);
    }

    #[test]
    fn exemption_orders_are_submitted_changed_and_deleted() {
        let listed = offline_demo::exemption_orders(today());
        let held = listed[0].held().unwrap();
        let details = kontofux_model::ExemptionDetails {
            amount: Money::from_minor(25_000, Currency::EUR),
            valid_from: today(),
            valid_to: None,
            marital_status: kontofux_model::MaritalStatus::MarriedJointly,
            partner_consent: true,
        };
        let order = |order, listed_times| OrderRequest::Exemption { order_ref: 9, order, listed_times };
        let delete = |held: &kontofux_model::HeldExemptionOrder| ExemptionChange::Delete {
            held: held.clone(),
            partner_consent: false,
        };
        for (order, tans) in [
            (order(ExemptionChange::Create(details.clone()), 0), 1),
            (order(ExemptionChange::Change { held: held.clone(), details }, 2), 2),
            (order(delete(&held), 2), 2),
        ] {
            let script = ScriptedInteraction::new();
            script.answer(pin());
            (0..tans).for_each(|_| script.answer(tan("222222")));
            let (result, prompts) = send(&order, &script);
            assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
            assert_eq!(prompts.len(), 1 + tans, "the list wants its own TAN");
        }
        let other = kontofux_model::HeldExemptionOrder { amount: Money::from_minor(1, Currency::EUR), ..held.clone() };
        for unlisted in [order(delete(&other), 2), order(delete(&held), 1)] {
            assert_eq!(prepare(today(), &connection(), &unlisted).unwrap_err().kind, BankErrorKind::NotFound);
        }
    }

    #[test]
    fn a_deletion_checks_no_payee() {
        let listed = standing_orders(&kontofux_model::offline_demo::ACCOUNTS[0], today()).remove(0);
        let order = OrderRequest::DeleteStandingOrder {
            order_ref: 9,
            account: account(0),
            held: listed.held().unwrap(),
            effective: None,
        };
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(tan("222222"));

        let (result, prompts) = send(&order, &script);

        assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
        assert!(matches!(&prompts[..], [Prompt::Secret(_), Prompt::Tan(tan)] if tan.payee_check.is_none()));
    }
}
