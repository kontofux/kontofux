/* payment_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Sending a transfer the way the app does it: validate the draft, let the
//! backend prepare it for review (offline), check what it prepared, store
//! the order as `Sending`, submit the reviewed order in a service session
//! over a pair of pipes against a fake FinTS bank with Verification of Payee,
//! and record the outcome. Covers acceptance, rejection, the payee warning (cancel / send
//! anyway) and every way the outcome can become unknown — which must never
//! lead to a second attempt.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::protocol::{ClientMessage, ServiceMessage};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, Capabilities, ClientInfo, ConnectionProtocol, ConnectionRef,
    DecoupledPrompt, FieldConversion, Operation, OrderField, OrderRequest, OrderResult, OrderSummary, PayeeCheck,
    PayeeVerificationPrompt, PaymentOutcome, PaymentRequest, PreparedOrder, Prompt, Request, Response, Secret,
    SecretPrompt, SupportedOperations, TanChallenge, TanPrompt,
};
use kontofux_banking_app::payments::{self, BeginError, Delivery};
use kontofux_core::{
    generate_end_to_end_reference, AccountType, BackendId, BankAccount, BookingStatus, ConnectionKind, Currency,
    Database, Date, FinTsPinTan, LinkDecision, Money, PayeeVerification, PaymentDraft, PaymentOrder, PaymentOrderKind,
    PaymentOrderState, PaymentRules, Timestamp,
};

const PIN: &str = "12345";
const TAN: &str = "987654";
const TODAY: Date = Date::new(2026, 11, 16).unwrap();
const NOW: Timestamp = Timestamp(1_794_830_400);

/// Payees of the fake bank, by IBAN.
const MATCHING: &str = "DE02120300000000202051";
const WRONG_NAME: &str = "DE89370400440532013000";
const CLOSE_NAME: &str = "DE75512108001245126199";
const REFUSED: &str = "AT611904300234573201";
const DROPS_CONNECTION: &str = "NL91ABNA0417164300";
const CRASHES: &str = "FR1420041010050500013M02606";
const DECOUPLED: &str = "GB29NWBK60161331926819";
/// The fake bank claims the user accepted a payee warning it never showed.
const CLAIMS_APPROVAL: &str = "BE68539007547034";
/// The fake bank prepares another amount than the order's.
const PREPARES_OTHER: &str = "IT60X0542811101000000123456";

fn backend_id() -> BackendId {
    BackendId::new("fakefints").unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A FinTS-like bank with Verification of Payee. Counts the payments that
/// reached it.
struct FakeBank {
    sent: Arc<AtomicUsize>,
}

impl FakeBank {
    fn pin(op: &Operation) -> Result<(), BankError> {
        let prompt =
            SecretPrompt { text: "Enter the PIN".into(), min_len: 5, max_len: 20, numeric: false, login: None };
        let pin = op.ask_secret(prompt).map_err(BankError::from)?;
        if pin.expose() != PIN {
            return Err(BankError::new(BankErrorKind::BadCredentials, "9942"));
        }
        Ok(())
    }

    fn tan(op: &Operation) -> Result<bool, BankError> {
        let prompt = TanPrompt {
            text: "Confirm the transfer".into(),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
            skippable: false,
        };
        let tan = op.ask_tan(prompt).map_err(BankError::from)?;
        Ok(tan.expose() == TAN)
    }

    fn result(payment: &PaymentRequest, outcome: PaymentOutcome) -> OrderResult {
        OrderResult {
            order_ref: payment.order_ref,
            outcome,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: kontofux_core::BankExtras::default(),
        }
    }
}

impl BankBackend for FakeBank {
    fn id(&self) -> BackendId {
        backend_id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: backend_id(),
            backend_name: "Fake FinTS".into(),
            components: vec![],
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            verification_of_payee: true,
            operations: SupportedOperations { transfers: true, ..SupportedOperations::default() },
            tan_kinds: kontofux_banking::SupportedTanKinds::default(),
        })
    }

    fn prepare_order(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        let OrderRequest::Transfer(payment) = order else { panic!("the fake bank only sends transfers") };
        if payment.purpose.len() > 105 {
            return Err(BankError::new(BankErrorKind::InvalidRequest, "the bank allows 3 purpose lines"));
        }
        // Umlauts are sent spelled out, as German banks do.
        let sent = payment.purpose.replace('ä', "ae");
        let conversions = (sent != payment.purpose)
            .then(|| FieldConversion {
                field: OrderField::Purpose,
                original: payment.purpose.clone(),
                sent: sent.clone(),
            })
            .into_iter()
            .collect();
        let amount = if payment.payee_iban == PREPARES_OTHER { eur(1) } else { payment.amount };
        Ok(PreparedOrder {
            summary: OrderSummary {
                kind: kontofux_banking::OrderKind::Transfer(payment.kind),
                account_iban: None,
                ordering_name: "Max Mustermann".into(),
                payee_name: payment.payee_name.clone(),
                payee_iban: payment.payee_iban.clone(),
                payee_bic: payment.payee_bic.clone(),
                amount,
                purpose: sent,
                end_to_end_reference: Some(payment.end_to_end_reference.clone()),
                price: None,
            },
            conversions,
            recipe: payment.order_ref.to_le_bytes().to_vec(),
        })
    }

    fn submit_order(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        order: &OrderRequest,
        prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        let OrderRequest::Transfer(payment) = order else { panic!("the fake bank only sends transfers") };
        assert_eq!(prepared.recipe, payment.order_ref.to_le_bytes(), "the order it prepared comes back");
        // A declined PIN or TAN authorizes nothing: the payment is
        // cancelled, and the backend says so.
        let declined = |error: BankError| match error.kind {
            BankErrorKind::Cancelled => Ok(Self::result(payment, PaymentOutcome::Cancelled)),
            _ => Ok(Self::result(payment, PaymentOutcome::Rejected { reason: error.bank_message, over_tan: false })),
        };
        if let Err(error) = Self::pin(op) {
            return declined(error);
        }
        self.sent.fetch_add(1, Ordering::SeqCst);
        let (verification, warning) = match payment.payee_iban.as_str() {
            WRONG_NAME => (PayeeVerification::NoMatch, "Der Name passt nicht zum Konto."),
            CLOSE_NAME => (
                PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) },
                "Der Name weicht ab.",
            ),
            _ => (PayeeVerification::Match, ""),
        };
        let mut result = Self::result(payment, PaymentOutcome::Accepted);
        result.payee_verification = Some(verification.clone());
        result.payee_warning_accepted = payment.payee_iban == CLAIMS_APPROVAL;
        if verification != PayeeVerification::Match {
            let prompt = PayeeVerificationPrompt {
                bank_message: warning.into(),
                check: PayeeCheck { result: Some(verification), detail: String::new() },
            };
            if op.confirm_payee(prompt).is_err() {
                return Ok(OrderResult { outcome: PaymentOutcome::Cancelled, ..result });
            }
            result.payee_warning_accepted = true;
        }
        if payment.payee_iban == DECOUPLED {
            let prompt = DecoupledPrompt {
                text: "Approve in the app".into(),
                polls_left: None,
                automatic: false,
                retry: false,
                payee_check: None,
                skippable: false,
            };
            // Approved in the app or not: once the order is with the bank
            // for approval, stopping here leaves it open.
            let checked = op.await_approval(prompt).and_then(|mut approval| approval.wait(Duration::from_secs(60)));
            if checked.is_err() {
                return Ok(OrderResult { outcome: PaymentOutcome::Unknown, ..result });
            }
        } else {
            match Self::tan(op) {
                Ok(true) => {}
                Ok(false) => {
                    let reason = Some("9941 TAN ungültig".to_owned());
                    return Ok(OrderResult { outcome: PaymentOutcome::Rejected { reason, over_tan: true }, ..result });
                }
                Err(error) => {
                    return declined(error).map(|declined| OrderResult { outcome: declined.outcome, ..result })
                }
            }
        }
        match payment.payee_iban.as_str() {
            REFUSED => {
                let reason = Some("9010 Auftrag abgelehnt".to_owned());
                Ok(OrderResult { outcome: PaymentOutcome::Rejected { reason, over_tan: false }, ..result })
            }
            DROPS_CONNECTION => Ok(OrderResult { outcome: PaymentOutcome::Unknown, ..result }),
            CRASHES => panic!("the backend crashed after sending"),
            _ => Ok(result),
        }
    }
}

/// What the "user" does when asked.
#[derive(Clone, Copy)]
enum Reply {
    /// PIN and TAN as given, payee warnings: send anyway.
    Insist,
    /// PIN and TAN as given, payee warnings: cancel the payment.
    Careful,
    /// Cancels the operation at the first prompt of this kind.
    CancelAt(&'static str),
}

fn answer(reply: Reply, prompt: &Prompt) -> Option<Answer> {
    let kind = match prompt {
        Prompt::Secret(_) => "pin",
        Prompt::Tan(_) => "tan",
        Prompt::PayeeVerification(_) => "payee",
        Prompt::Credential(_) => "credential",
        Prompt::OpenLink(_) => "link",
        Prompt::SignIn(_) => "sign-in",
        Prompt::Decoupled(_) => "decoupled",
    };
    match (reply, kind) {
        (Reply::CancelAt(at), kind) if at == kind => None,
        (_, "pin") => Some(Answer::Secret(Secret::new(PIN.into()))),
        (_, "tan") => Some(Answer::Secret(Secret::new(TAN.into()))),
        (Reply::Careful, "payee") => Some(Answer::Cancel),
        (_, "payee") => Some(Answer::Approved),
        (_, "decoupled") => Some(Answer::CheckNow),
        _ => unreachable!(),
    }
}

/// Runs `request` against a fresh fake bank; returns the delivery as the
/// app sees it and the prompts shown.
fn run(request: Request, reply: Reply, sent: &Arc<AtomicUsize>) -> (Delivery, Vec<Prompt>) {
    let (mut client, service) = duplex_pipe().unwrap();
    let config = ServiceConfig {
        handshake_timeout: Duration::from_secs(5),
        prompt_timeout: Duration::from_secs(5),
        ..ServiceConfig::default()
    };
    let bank = FakeBank { sent: Arc::clone(sent) };
    let thread = thread::spawn(move || {
        let (input, output) = service.into_split();
        serve(bank, input, output, config)
    });
    let mut session = ClientSession::new();
    framing::write_frame(&mut client, &framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
    session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
    let ready: ServiceMessage = framing::read_message(&mut client).unwrap();
    assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(_)));
    let start = session.start(request, None, vec![], ClientInfo::default()).unwrap();
    framing::write_message(&mut client, &start).unwrap();

    let mut prompts = Vec::new();
    let outcome = loop {
        let message: ServiceMessage = framing::read_message(&mut client).unwrap();
        match session.receive(message).unwrap() {
            ClientEvent::Prompt { id, prompt } => {
                let message = match answer(reply, &prompt) {
                    Some(answer) => session.answer(id, answer),
                    None => session.cancel(),
                };
                prompts.push(prompt);
                if let Some(message) = message {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            // The app stores what it got and answers.
            ClientEvent::Checkpoint { id, .. } => {
                if let Some(message) = session.checkpoint_done(id, true) {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            ClientEvent::Finished { outcome, .. } => break outcome,
            ClientEvent::Event(_) | ClientEvent::PromptClosed(_) | ClientEvent::Received => {}
            ClientEvent::Ready(_) => panic!("second ready"),
        }
    };
    framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
    thread.join().unwrap().unwrap();
    // As the app maps it: an answer is taken, an error leaves the outcome
    // unknown.
    let delivery = match outcome {
        Ok(response) => Delivery::Answered(response),
        Err(_) => Delivery::Failed,
    };
    (delivery, prompts)
}

/// A database with one linked account (id 1).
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
    let connection = db.add_bank_connection("Bank".into(), kind, backend_id(), Some("1".into()));
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(500_000));
    let remote =
        BankAccount { backend_ref: Some("11".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
    db
}

/// Validates a transfer to `iban` with `purpose` the way the app does.
fn validated(iban: &str, purpose: &str) -> PaymentOrder {
    let draft = PaymentDraft {
        account_id: 1,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: iban.into(),
        payee_bic: None,
        amount: eur(12_345),
        purpose: purpose.into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: TODAY, instant_transfers: false, dated_transfers: false };
    PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, NOW).unwrap()
}

/// Validates a transfer to `iban` with `purpose` and lets the backend
/// prepare it, the way the app does; returns the order (its id reserved)
/// and what the backend prepared, unchecked.
fn prepared_with(
    db: &mut Database,
    iban: &str,
    purpose: &str,
    sent: &Arc<AtomicUsize>,
) -> (PaymentOrder, Result<PreparedOrder, Delivery>) {
    let mut order = validated(iban, purpose);
    let request = payments::prepare_request(db, &mut order).expect("a transfer is prepared");
    let (delivery, prompts) = run(request, Reply::Insist, sent);
    assert!(prompts.is_empty(), "preparing asks nothing");
    match delivery {
        Delivery::Answered(Response::Prepared(prepared)) => (order, Ok(prepared)),
        other => (order, Err(other)),
    }
}

/// [`prepared_with`] and the app's check of it, as before the review page.
fn reviewed(db: &mut Database, iban: &str, sent: &Arc<AtomicUsize>) -> (PaymentOrder, PreparedOrder) {
    let (order, prepared) = prepared_with(db, iban, "Rechnung 4711", sent);
    let prepared = prepared.expect("prepared");
    payments::check_prepared(db, &order, &prepared).unwrap();
    (order, prepared)
}

/// Sends a transfer to `iban`; returns the database, the order id and the
/// prompts shown.
fn send(iban: &str, reply: Reply) -> (Database, u64, Vec<Prompt>, Arc<AtomicUsize>) {
    let mut db = database();
    let sent = Arc::new(AtomicUsize::new(0));
    let (order, prepared) = reviewed(&mut db, iban, &sent);
    let (id, request) = payments::begin_sending(&mut db, order, prepared, NOW).unwrap();
    assert_eq!(*db.payment_order(id).unwrap().state(), PaymentOrderState::Sending, "stored before sending");
    let (delivery, prompts) = run(request, reply, &sent);
    payments::finish_sending(&mut db, id, delivery, NOW).unwrap();
    (db, id, prompts, sent)
}

fn state(db: &Database, id: u64) -> PaymentOrderState {
    db.payment_order(id).unwrap().state().clone()
}

#[test]
fn a_transfer_to_a_matching_payee_is_accepted() {
    let (db, id, prompts, sent) = send(MATCHING, Reply::Insist);
    assert_eq!(state(&db, id), PaymentOrderState::Accepted);
    let order = db.payment_order(id).unwrap();
    assert_eq!(order.payee_verification(), Some(&PayeeVerification::Match));
    assert!(!order.payee_warning_accepted());
    assert!(matches!(prompts.as_slice(), [Prompt::Secret(_), Prompt::Tan(_)]), "{prompts:?}");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[test]
fn a_transfer_the_bank_refuses_is_rejected_with_its_reason() {
    let (db, id, _, _) = send(REFUSED, Reply::Insist);
    assert_eq!(state(&db, id), PaymentOrderState::Rejected { reason: Some("9010 Auftrag abgelehnt".into()) });
}

#[test]
fn preparing_refuses_what_the_bank_wouldnt_take_and_nothing_is_stored() {
    let mut db = database();
    let sent = Arc::new(AtomicUsize::new(0));
    let (_, prepared) = prepared_with(&mut db, MATCHING, &"x".repeat(120), &sent);
    assert_eq!(prepared, Err(Delivery::Failed));
    assert_eq!(db.payment_orders().count(), 0);
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[test]
fn the_review_shows_what_is_sent_other_than_written() {
    let mut db = database();
    let sent = Arc::new(AtomicUsize::new(0));
    let (order, prepared) = prepared_with(&mut db, MATCHING, "Miete März", &sent);
    let prepared = prepared.unwrap();
    payments::check_prepared(&db, &order, &prepared).unwrap();
    let conversion = prepared.conversion(OrderField::Purpose).unwrap();
    assert_eq!((conversion.original.as_str(), conversion.sent.as_str()), ("Miete März", "Miete Maerz"));
    assert_eq!(prepared.summary.purpose, "Miete Maerz");
}

#[test]
fn a_prepared_order_that_isnt_the_users_is_never_reviewed_or_sent() {
    let mut db = database();
    let sent = Arc::new(AtomicUsize::new(0));
    let (order, prepared) = prepared_with(&mut db, PREPARES_OTHER, "Rechnung 4711", &sent);
    let prepared = prepared.unwrap();
    assert_eq!(payments::check_prepared(&db, &order, &prepared), Err(BeginError::NotReviewed("the amount")));
    assert!(payments::begin_sending(&mut db, order, prepared, NOW).is_err());
    assert_eq!(db.payment_orders().count(), 0, "nothing stored, nothing sent");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
}

#[test]
fn a_payee_warning_lets_the_user_cancel_the_payment() {
    let (db, id, prompts, _) = send(WRONG_NAME, Reply::Careful);
    assert_eq!(state(&db, id), PaymentOrderState::Cancelled);
    let [Prompt::Secret(_), Prompt::PayeeVerification(prompt)] = prompts.as_slice() else { panic!("{prompts:?}") };
    assert_eq!(prompt.check.result, Some(PayeeVerification::NoMatch));
    assert_eq!(prompt.bank_message, "Der Name passt nicht zum Konto.");
    let order = db.payment_order(id).unwrap();
    assert!(!order.payee_warning_accepted());
    assert_eq!(order.payee_verification(), Some(&PayeeVerification::NoMatch));
}

#[test]
fn sending_anyway_after_a_payee_warning_is_recorded() {
    let (db, id, prompts, _) = send(WRONG_NAME, Reply::Insist);
    assert_eq!(state(&db, id), PaymentOrderState::Accepted);
    assert!(db.payment_order(id).unwrap().payee_warning_accepted());
    assert!(matches!(prompts.as_slice(), [Prompt::Secret(_), Prompt::PayeeVerification(_), Prompt::Tan(_)]));
}

#[test]
fn a_payee_warning_the_user_never_saw_is_not_recorded_as_accepted() {
    let (db, id, prompts, _) = send(CLAIMS_APPROVAL, Reply::Insist);
    assert!(!prompts.iter().any(|prompt| matches!(prompt, Prompt::PayeeVerification(_))));
    assert_eq!(state(&db, id), PaymentOrderState::Accepted);
    assert!(!db.payment_order(id).unwrap().payee_warning_accepted(), "the app's own record decides");
}

#[test]
fn a_close_match_shows_the_banks_suggested_name() {
    let (_, _, prompts, _) = send(CLOSE_NAME, Reply::Careful);
    let Some(Prompt::PayeeVerification(prompt)) = prompts.get(1) else { panic!("{prompts:?}") };
    assert_eq!(
        prompt.check.result,
        Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) })
    );
}

#[test]
fn declining_the_pin_or_tan_cancels_before_anything_is_authorized() {
    for at in ["pin", "tan"] {
        let (db, id, _, _) = send(MATCHING, Reply::CancelAt(at));
        assert_eq!(state(&db, id), PaymentOrderState::Cancelled, "{at}");
    }
}

/// The outcome is unknown and the order can never be sent again.
fn assert_unknown_and_never_resent(db: &mut Database, id: u64, sent: &Arc<AtomicUsize>) {
    assert_eq!(state(db, id), PaymentOrderState::Unknown);
    assert_eq!(sent.load(Ordering::SeqCst), 1, "sent exactly once");
    let stored = db.payment_order(id).unwrap().clone();
    let target = payments::target(db, stored.account_id()).unwrap();
    let request = payments::order_request(&stored, &target).unwrap();
    let OrderRequest::Transfer(payment) = &request else { panic!("{request:?}") };
    let prepared = PreparedOrder {
        summary: OrderSummary {
            kind: kontofux_banking::OrderKind::Transfer(payment.kind),
            account_iban: None,
            ordering_name: "Max Mustermann".into(),
            payee_name: payment.payee_name.clone(),
            payee_iban: payment.payee_iban.clone(),
            payee_bic: payment.payee_bic.clone(),
            amount: payment.amount,
            purpose: payment.purpose.clone(),
            end_to_end_reference: Some(payment.end_to_end_reference.clone()),
            price: None,
        },
        conversions: vec![],
        recipe: payment.order_ref.to_le_bytes().to_vec(),
    };
    assert_eq!(prepared.check_describes(&request), Ok(()));
    assert!(matches!(
        payments::begin_sending(db, stored, prepared, NOW),
        Err(BeginError::Order(kontofux_core::PaymentOrderError::NotValidated))
    ));
    assert_eq!(db.payment_orders().count(), 1);
}

#[test]
fn a_dropped_connection_after_sending_leaves_the_outcome_unknown() {
    let (mut db, id, _, sent) = send(DROPS_CONNECTION, Reply::Insist);
    assert_unknown_and_never_resent(&mut db, id, &sent);
}

#[test]
fn cancelling_a_pending_approval_leaves_the_outcome_unknown() {
    let (mut db, id, prompts, sent) = send(DECOUPLED, Reply::CancelAt("decoupled"));
    assert!(matches!(prompts.last(), Some(Prompt::Decoupled(_))));
    assert_unknown_and_never_resent(&mut db, id, &sent);
}

#[test]
fn a_backend_failing_after_sending_leaves_the_outcome_unknown() {
    let (mut db, id, _, sent) = send(CRASHES, Reply::Insist);
    assert_unknown_and_never_resent(&mut db, id, &sent);
}

#[test]
fn a_restart_while_sending_leaves_the_outcome_unknown_until_a_sync_shows_the_booking() {
    let mut db = database();
    let sent = Arc::new(AtomicUsize::new(0));
    let (order, prepared) = reviewed(&mut db, MATCHING, &sent);
    let (id, _request) = payments::begin_sending(&mut db, order, prepared, NOW).unwrap();
    // The app stops before the outcome arrives; on the next start:
    assert_eq!(db.recover_interrupted_payments(Timestamp(NOW.0 + 600)), [id]);
    assert_eq!(state(&db, id), PaymentOrderState::Unknown);

    let reference = db.payment_order(id).unwrap().end_to_end_reference().to_owned();
    let booking = kontofux_core::Transaction {
        amount: eur(-12_345),
        booking_date: Date::new(2026, 11, 17).unwrap(),
        status: BookingStatus::Booked,
        end_to_end_reference: Some(reference),
        ..kontofux_core::Transaction::default()
    };
    db.add_transaction(1, booking).unwrap();
    assert_eq!(db.reconcile_payment_orders(1, Timestamp(NOW.0 + 86_400)).matched, [id]);
    assert_eq!(state(&db, id), PaymentOrderState::Accepted);
}
