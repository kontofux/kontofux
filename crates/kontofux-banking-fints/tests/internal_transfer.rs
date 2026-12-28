/* internal_transfer.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Transfers to the accounts the bank keeps as recipients (`HKCUM`), against
//! the library's mock bank: sent once and only as what they are. Where the
//! bank doesn't name the payee's account, nothing is sent, and never a
//! normal transfer instead.

mod support;

use kontofux_banking::types::AccountRef;
use kontofux_banking::{
    BankErrorKind, OrderKind, OrderRequest, OrderResult, PaymentKind, PaymentOutcome, PaymentRequest, RequestProblem,
};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::SegmentId;
use kontofux_fints_testkit::bank::{At, Fault, MockRecipientAccount, Reshape, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{Availability, BankService, Currency, DoubtReason, Money, MoreServices, TrackedStatus};

use crate::support::app::{not_sent_kind, statuses, tracked, App};

const LIST: Transaction = Transaction::RecipientAccounts;
const TRANSFER: Transaction = Transaction::InternalTransfer;

/// A bank that keeps the user's second account as recipient for the first
/// and needs no TAN for transfers to it.
fn bank() -> Scenario {
    Scenario::new().recipient_account(recipient(fixtures::SECOND_IBAN)).sca(TRANSFER, Sca::NotRequired)
}

fn recipient(iban: &str) -> MockRecipientAccount {
    MockRecipientAccount::new(fixtures::iban(fixtures::IBAN), fixtures::iban(iban), fixtures::HOLDER)
}

fn to(iban: &str) -> OrderRequest {
    OrderRequest::Transfer(PaymentRequest {
        order_ref: 5,
        account: AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() },
        kind: PaymentKind::Internal,
        payee_name: fixtures::HOLDER.into(),
        payee_iban: iban.into(),
        payee_bic: None,
        amount: Money::from_minor(20_000, Currency::EUR),
        purpose: "Rücklage".into(),
        end_to_end_reference: "KFX-TEST-5".into(),
    })
}

/// How often the bank was asked for the recipients and sent an internal
/// transfer, and what it executed.
fn sent(app: &App) -> (u32, u32, usize) {
    let ledger = app.mock.ledger();
    assert_eq!(ledger.submissions(Transaction::CreditTransfer), 0, "never as a normal transfer");
    (ledger.submissions(LIST), ledger.submissions(TRANSFER), ledger.executed().len())
}

/// Nothing was sent, as the bank doesn't take one to that account.
fn assert_not_a_recipient(app: &App, result: &OrderResult) {
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
    assert_eq!(error.kind, BankErrorKind::InvalidRequest);
    assert_eq!(error.problem, Some(RequestProblem::NotAnInternalRecipient));
    assert_eq!((sent(app).1, sent(app).2), (0, 0));
    assert!(app.tracked().is_empty(), "nothing in doubt");
}

#[test]
fn a_transfer_to_an_account_the_bank_lists_is_sent_once_as_reviewed() {
    let mut app = App::new(bank());
    let order = to(fixtures::SECOND_IBAN);
    let set_up = app.messages();

    let prepared = app.prepare(&order).unwrap();

    assert_eq!(prepared.summary.kind, OrderKind::Transfer(PaymentKind::Internal));
    assert_eq!(prepared.summary.purpose, "Ruecklage");
    assert_eq!(app.messages(), set_up, "preparing sends nothing");

    let result = app.send(&order);

    assert_eq!((result.outcome, result.payee_verification), (PaymentOutcome::Accepted, None));
    assert_eq!(app.script.prompts().len(), 1, "only the PIN: {:?}", app.script.prompts());
    assert_eq!(sent(&app), (1, 1, 1), "the list right before the transfer");
    assert_eq!(app.mock.ledger().executed()[0].transaction(), TRANSFER);
    assert_eq!(statuses(&app), [tracked(5, TrackedStatus::Accepted)]);
}

#[test]
fn an_account_the_bank_doesnt_list_gets_nothing() {
    let mut app = App::new(bank());
    let result = app.send(&to(fixtures::PAYEE_IBAN));
    assert_not_a_recipient(&app, &result);
    assert_eq!(sent(&app).0, 1);

    // Its entry in the list can't be read.
    let spoiled = Reshape::Bytes {
        segment: SegmentId::from_static("HICUB"),
        find: fixtures::PAYEE_IBAN.as_bytes().to_vec(),
        replace: b"DE84000000009876543211".to_vec(),
    };
    let scenario = bank().recipient_account(recipient(fixtures::PAYEE_IBAN)).reshape(At::Transaction(LIST), [spoiled]);
    let mut app = App::new(scenario);
    let result = app.send(&to(fixtures::PAYEE_IBAN));
    assert_not_a_recipient(&app, &result);
}

/// The TAN of an order is for the order: nobody is asked for one to see the
/// list, also where the bank didn't announce that it wants one.
#[test]
fn a_list_that_needs_a_tan_is_never_asked_for_one() {
    let wants_tan = bank().sca(LIST, Sca::Required);
    for scenario in [wants_tan.clone(), wants_tan.hipins_without_tan(LIST)] {
        let mut app = App::new(scenario);
        let result = app.send(&to(fixtures::SECOND_IBAN));
        assert_not_a_recipient(&app, &result);
        assert!(app.script.prompts().len() <= 1, "at most the PIN: {:?}", app.script.prompts());
    }
}

#[test]
fn a_lost_list_sends_nothing_and_a_lost_answer_is_in_doubt() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(bank().fault(At::Transaction(LIST), lost));
    let result = app.send(&to(fixtures::SECOND_IBAN));
    assert_eq!(not_sent_kind(&result), BankErrorKind::Network, "the bank may take it: {result:?}");
    assert_eq!(sent(&app), (1, 0, 0));
    assert!(app.tracked().is_empty());

    let mut app = App::new(bank().fault(At::Transaction(TRANSFER), lost));
    let result = app.send(&to(fixtures::SECOND_IBAN));
    assert_eq!(result.outcome, PaymentOutcome::Unknown);
    assert_eq!(sent(&app), (1, 1, 1), "sent and executed once");
    assert_eq!(statuses(&app), [tracked(5, TrackedStatus::InDoubt(DoubtReason::NoAnswer))]);
}

#[test]
fn what_the_bank_doesnt_offer_is_refused_before_anything_is_sent() {
    let mut app = App::new(bank().not_offered(TRANSFER));
    let set_up = app.messages();
    let refused = app.prepare(&to(fixtures::SECOND_IBAN)).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::Unsupported);
    assert_eq!(app.messages(), set_up);

    // The account itself.
    let refused = App::new(bank()).prepare(&to(fixtures::IBAN)).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
}

/// The app offers it only where the bank says that it takes them, and where
/// its list of recipients needs no TAN of its own.
#[test]
fn the_service_is_reported_only_where_it_can_be_used() {
    let availability = |scenario| {
        let mut app = App::new(scenario);
        // Any operation on the login reports what its bank offers.
        let _ = app.prepare(&to(fixtures::SECOND_IBAN));
        let report = app.report.as_ref().expect("a login report");
        let is_first = |account: &AccountRef| account.iban.as_deref() == Some(fixtures::IBAN);
        let entry = report.accounts.iter().find(|entry| is_first(&entry.account)).expect("the account");
        MoreServices::availability(Some(entry.services.more), BankService::InternalTransfer)
    };
    assert_eq!(availability(bank()), Availability::Offered);
    assert_eq!(availability(bank().not_offered(TRANSFER)), Availability::NotOffered);
    let list_needs_tan = availability(bank().sca(LIST, Sca::Required));
    assert!(!list_needs_tan.is_usable(), "{list_needs_tan:?}");
}
