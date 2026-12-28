/* returned_debits.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Returning a direct debit through the backend the way the app runs it:
//! listed, prepared, reviewed and sent, against the library's mock bank
//! (never the network, never a real bank). What was reviewed is what the
//! bank gets; an open outcome is never reported as failed and nothing is
//! sent twice.

mod support;

use kontofux_banking::types::AccountRef;
use kontofux_banking::{BankBackend, BankError, BankErrorKind, HeldListing, OrderKind, OrderRequest, PaymentOutcome};
use kontofux_banking_fints::mapping::bank_date;
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::ReturnCode;
use kontofux_fints_testkit::bank::{At, Fault, MockReturnableDebit, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{
    Availability, BankService, Currency, Money, MoreServices, ReturnReason, ReturnableDebit, TrackedStatus,
};

use crate::support::app::{answers, connection, not_sent_kind, statuses, today, tracked, App};

const LIST: Transaction = Transaction::ReturnableDebits;
const RETURN: Transaction = Transaction::ReturnDirectDebit;

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn account() -> AccountRef {
    AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() }
}

fn mock_debit(id: &str) -> MockReturnableDebit {
    let (own, creditor) = (fixtures::iban(fixtures::IBAN), fixtures::iban(fixtures::PAYEE_IBAN));
    let day = bank_date(today().add_days(-3)).unwrap();
    MockReturnableDebit::new(own, id, day, fixtures::euros(4_990), "Sportverein Müller", creditor)
        .references("E2E-1", "MANDAT-7", fixtures::CREDITOR_ID)
        .purpose("Beitrag für Müller")
}

fn bank() -> Scenario {
    Scenario::new().returnable_debit(mock_debit("D-1")).debit_return_price(fixtures::euros(350))
}

fn list(app: &mut App) -> Result<HeldListing<ReturnableDebit>, BankError> {
    app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN]),
        |backend, op| backend.list_returnable_debits(op, &connection(), &account()),
    )
}

fn the_debit(app: &mut App) -> ReturnableDebit {
    let listing = list(app).unwrap();
    assert_eq!((listing.cut_short, listing.left_out), (false, 0));
    let [debit] = listing.orders.as_slice() else { panic!("{listing:?}") };
    debit.clone()
}

fn return_of(debit: &ReturnableDebit, order_ref: u64, reason: ReturnReason) -> OrderRequest {
    OrderRequest::ReturnDebit {
        order_ref,
        account: account(),
        payment: debit.payment.clone(),
        details: debit.details.clone(),
        reason,
    }
}

#[test]
fn a_listed_debit_is_returned_once_as_reviewed() {
    for (by_data, reason) in [(false, ReturnReason::Disputed), (true, ReturnReason::NoMandate)] {
        let mut app = App::new(bank().debit_return_needs_order_data(by_data));
        let debit = the_debit(&mut app);
        assert_eq!((debit.payment.payee_name.as_str(), debit.payment.amount), ("Sportverein Müller", eur(4_990)));
        assert_eq!(debit.payment.payee_iban, fixtures::PAYEE_IBAN);
        assert_eq!(debit.details.booked_on, today().add_days(-3));
        assert_eq!(debit.details.bank_id.as_deref(), Some("D-1"));
        assert_eq!(debit.details.mandate_reference.as_deref(), Some("MANDAT-7"));
        assert!(!debit.returned);
        let order = return_of(&debit, 5, reason);
        let before = app.messages();

        let prepared = app.prepare(&order).unwrap();

        assert_eq!(app.messages(), before, "preparing sends nothing");
        assert_eq!(prepared.summary.kind, OrderKind::ReturnDebit { details: debit.details.clone(), reason });
        assert_eq!(prepared.summary.payee_name, "Sportverein Müller", "as listed");
        assert_eq!((prepared.summary.amount, prepared.summary.price), (eur(4_990), Some(eur(350))));
        assert!(prepared.conversions.is_empty());

        let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

        assert_eq!((result.order_ref, result.outcome, result.payee_verification), (5, PaymentOutcome::Accepted, None));
        assert_eq!((app.mock.ledger().submissions(RETURN), app.executed()), (1, 1));
        assert_eq!(statuses(&app), [tracked(5, TrackedStatus::Accepted)]);
        let now = the_debit(&mut app);
        assert!(now.returned, "the bank lists it as returned");
    }
}

/// What the library keeps and what was reviewed must be the same debit.
#[test]
fn another_debit_than_the_one_reviewed_is_never_sent() {
    let scenario = bank().returnable_debit(mock_debit("D-2"));
    let mut app = App::new(scenario);
    let listing = list(&mut app).unwrap();
    let [first, second] = listing.orders.as_slice() else { panic!("{listing:?}") };
    let (order, other) = (return_of(first, 5, ReturnReason::Disputed), return_of(second, 5, ReturnReason::Disputed));
    let (reviewed, prepared_other) = (app.prepare(&order).unwrap(), app.prepare(&other).unwrap());
    let before = app.messages();

    let mut exchanged = reviewed.clone();
    exchanged.recipe = prepared_other.recipe.clone();
    for (order, prepared) in [(&order, &prepared_other), (&order, &exchanged), (&other, &reviewed)] {
        let result = app.submit(order, prepared, |_| {});
        assert_eq!(not_sent_kind(&result), BankErrorKind::InvalidRequest);
    }
    let otherwise = return_of(first, 5, ReturnReason::NoMandate);
    assert_eq!(not_sent_kind(&app.submit(&otherwise, &reviewed, |_| {})), BankErrorKind::InvalidRequest);
    assert_eq!((app.messages(), app.executed()), (before, 0));
}

#[test]
fn a_lost_answer_leaves_the_return_unknown_and_sends_it_once() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(bank().sca(RETURN, Sca::Exempt).fault(At::Transaction(RETURN), lost));
    let debit = the_debit(&mut app);

    let result = app.send(&return_of(&debit, 5, ReturnReason::Disputed));

    assert_eq!(result.outcome, PaymentOutcome::Unknown);
    assert_eq!(app.mock.ledger().submissions(RETURN), 1);
    assert!(matches!(statuses(&app)[..], [(Some(5), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
}

/// The answer to the TAN is lost: the bank may have carried the return out.
#[test]
fn a_connection_lost_after_the_tan_leaves_the_return_unknown() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(bank().sca(LIST, Sca::Exempt).fault(At::Authorisation, lost));
    let debit = the_debit(&mut app);

    let result = app.send(&return_of(&debit, 5, ReturnReason::Disputed));

    assert_eq!(result.outcome, PaymentOutcome::Unknown);
    assert_eq!((app.mock.ledger().submissions(RETURN), app.executed()), (1, 1), "it was carried out");
    assert!(matches!(statuses(&app)[..], [(Some(5), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
}

#[test]
fn a_return_without_the_right_tan_is_certainly_not_carried_out() {
    for (secrets, cancelled) in [(&[][..], true), (&[fixtures::PIN][..], true), (&[fixtures::PIN, "000000"][..], false)]
    {
        let mut app = App::new(bank());
        let debit = the_debit(&mut app);
        let order = return_of(&debit, 5, ReturnReason::Disputed);
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, secrets));

        if cancelled {
            assert_eq!(result.outcome, PaymentOutcome::Cancelled, "{secrets:?}");
        } else {
            assert!(matches!(result.outcome, PaymentOutcome::Rejected { over_tan: true, .. }), "{result:?}");
        }
        assert_eq!(app.executed(), 0, "{secrets:?}");
        assert!(app.tracked().is_empty(), "nothing in doubt");
        assert!(!the_debit(&mut app).returned);
    }
}

#[test]
fn a_refused_return_is_refused_with_the_banks_words() {
    let expired = Scenario::new().returnable_debit(mock_debit("D-1").expired());
    let refused = bank().reject(RETURN, ReturnCode::new(9210).unwrap(), "Auftrag abgelehnt");
    for (scenario, says) in [(expired, "Rückgabefrist"), (refused, "Auftrag abgelehnt")] {
        let mut app = App::new(scenario);
        let debit = the_debit(&mut app);
        let result = app.send(&return_of(&debit, 5, ReturnReason::Disputed));
        let PaymentOutcome::Rejected { reason: Some(reason), over_tan: false } = &result.outcome else {
            panic!("{result:?}")
        };
        assert!(reason.contains(says), "{reason}");
        assert_eq!(app.executed(), 0);
    }
}

/// Such a bank finds a debit by its id only, so it is told before the review.
#[test]
fn a_debit_the_bank_couldnt_find_is_refused_before_the_review() {
    let mut app = App::new(Scenario::new().returnable_debit(mock_debit("D-1").without_order_id()));
    let debit = the_debit(&mut app);
    assert_eq!(debit.details.bank_id, None);
    let before = app.messages();
    let refused = app.prepare(&return_of(&debit, 5, ReturnReason::Disputed)).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
    assert_eq!(app.messages(), before);
}

#[test]
fn the_services_are_reported_as_the_bank_offers_them() {
    let offered = |scenario| {
        let mut app = App::new(scenario);
        let _ = list(&mut app);
        let report = app.report.as_ref().expect("a login report");
        let is_first = |account: &AccountRef| account.iban.as_deref() == Some(fixtures::IBAN);
        let entry = report.accounts.iter().find(|entry| is_first(&entry.account)).expect("the account");
        [BankService::ReturnableDebits, BankService::DirectDebitReturn]
            .map(|service| MoreServices::availability(Some(entry.services.more), service))
    };
    assert_eq!(offered(bank()), [Availability::Offered; 2]);
    assert_eq!(offered(bank().not_offered(RETURN)), [Availability::Offered, Availability::NotOffered]);
    assert_eq!(offered(bank().not_offered(LIST)), [Availability::NotOffered, Availability::Offered]);
}

#[test]
fn a_bank_that_lists_none_or_doesnt_offer_the_list_says_so() {
    assert_eq!(list(&mut App::new(Scenario::new())).unwrap(), HeldListing::all(vec![]));
    let refused = list(&mut App::new(bank().not_offered(LIST))).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::Unsupported);
}
