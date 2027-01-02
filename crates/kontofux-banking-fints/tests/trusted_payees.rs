/* trusted_payees.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The payees a login trusts, through the backend the way the app runs it:
//! listed, and added, changed and removed by orders that are prepared,
//! reviewed and sent, against the library's mock bank (never the network,
//! never a real bank). Before a change or removal is sent the list is read
//! again: an entry that isn't exactly as the user saw it is left alone.

mod support;

use kontofux_banking::{
    BankBackend, BankError, BankErrorKind, Event, OrderKind, OrderRequest, PaymentOutcome, Progress, Prompt,
    RequestProblem, TrustedPayees,
};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::ReturnCode;
use kontofux_fints_testkit::bank::{At, Fault, MockBank, MockTrustedPayee, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{
    Availability, BankService, Currency, Money, MoreServices, TrackedStatus, TrustedPayee, TrustedPayeeDetails,
    TrustedPayeeOrder, TrustedPayeeParts,
};

use crate::support::app::{answers, connection, statuses, tracked, App};

const LIST: Transaction = Transaction::TrustedPayees;
const ADD: Transaction = Transaction::AddTrustedPayee;
const CHANGE: Transaction = Transaction::ChangeTrustedPayee;
const REMOVE: Transaction = Transaction::RemoveTrustedPayee;

fn landlord(id: &str) -> MockTrustedPayee {
    MockTrustedPayee::new(id, "Max Vermieter", fixtures::iban(fixtures::PAYEE_IBAN)).called("Miete")
}

/// A bank with one entry that asks no TAN for the list, and one for orders.
fn bank() -> Scenario {
    Scenario::new().trusted_payee(landlord("1")).sca(LIST, Sca::Exempt)
}

fn list(app: &mut App) -> Result<TrustedPayees, BankError> {
    app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN]),
        |backend, op| backend.list_trusted_payees(op, &connection()),
    )
}

fn entries(app: &mut App) -> Vec<TrustedPayee> {
    let listing = list(app).unwrap().listing;
    assert_eq!((listing.cut_short, listing.left_out), (false, 0));
    listing.orders
}

fn the_entry(app: &mut App) -> TrustedPayee {
    let [entry] = entries(app).try_into().unwrap();
    entry
}

fn order(order: TrustedPayeeOrder) -> OrderRequest {
    OrderRequest::TrustedPayee { order_ref: 5, order }
}

fn renamed(entry: &TrustedPayee, entry_name: &str) -> OrderRequest {
    let details = TrustedPayeeDetails {
        entry_name: entry_name.into(),
        name: entry.name.clone().unwrap(),
        iban: entry.iban.clone().unwrap(),
        bic: entry.bic.clone(),
    };
    order(TrustedPayeeOrder::Change { entry: entry.clone(), details })
}

fn removal(entry: &TrustedPayee) -> OrderRequest {
    order(TrustedPayeeOrder::Remove(entry.clone()))
}

fn addition(entry_name: &str) -> OrderRequest {
    order(TrustedPayeeOrder::Add(TrustedPayeeDetails {
        entry_name: entry_name.into(),
        name: "Erika Musterfrau".into(),
        iban: fixtures::SECOND_IBAN.into(),
        bic: None,
    }))
}

fn steps(app: &App) -> Vec<Progress> {
    let step = |event| if let Event::Progress(step) = event { Some(step) } else { None };
    app.script.events().into_iter().filter_map(step).collect()
}

#[test]
fn the_list_says_what_the_bank_says() {
    // Only version 1 of the list may name an entry by its id alone.
    let scenario = bank().trusted_payee(landlord("2").id_only()).segment_versions(LIST, &[1]);
    let mut app = App::new(scenario.trusted_payee_changes(true, false, false));
    let TrustedPayees { listing, changeable } = list(&mut app).unwrap();
    assert_eq!(changeable, Some(TrustedPayeeParts { entry_name: true, name: false, account: false }));
    let [landlord, bare] = listing.orders.as_slice() else { panic!("{}", listing.orders.len()) };
    assert_eq!((landlord.id.as_str(), landlord.entry_name.as_deref()), ("1", Some("Miete")));
    assert_eq!(landlord.name.as_deref(), Some("Max Vermieter"));
    assert_eq!(landlord.iban.as_deref(), Some(fixtures::PAYEE_IBAN));
    assert!(landlord.bic.is_some());
    assert_eq!(*bare, TrustedPayee { id: "2".into(), entry_name: None, name: None, iban: None, bic: None });

    assert_eq!(entries(&mut App::new(Scenario::new())), []);
    let refused = list(&mut App::new(bank().not_offered(LIST))).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::Unsupported);
}

#[test]
fn an_entry_is_added_as_reviewed() {
    for needs_account in [false, true] {
        let mut app = App::new(bank().trusted_payees_need_account(needs_account));
        let order = addition("Oma");
        let before = app.messages();

        let prepared = app.prepare(&order).unwrap();

        assert_eq!(app.messages(), before, "preparing sends nothing");
        let OrderRequest::TrustedPayee { order: what, .. } = &order else { unreachable!() };
        assert_eq!(prepared.summary.kind, OrderKind::TrustedPayee(what.clone().into()));
        assert_eq!(prepared.summary.payee_name, "Erika Musterfrau");
        assert_eq!(prepared.summary.payee_iban, fixtures::SECOND_IBAN);
        assert_eq!(prepared.summary.amount, Money::zero(Currency::EUR));
        assert_eq!((&prepared.summary.account_iban, prepared.summary.ordering_name.as_str()), (&None, ""));
        assert!(prepared.conversions.is_empty());

        let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

        assert_eq!((result.order_ref, result.outcome), (5, PaymentOutcome::Accepted));
        assert_eq!((app.mock.ledger().submissions(ADD), app.mock.ledger().submissions(LIST)), (1, 0));
        assert_eq!(steps(&app), [Progress::LoggingIn, Progress::Order], "nothing is read first");
        assert_eq!(statuses(&app), [tracked(5, TrackedStatus::Accepted)]);
        let added = entries(&mut app).into_iter().find(|entry| entry.entry_name.as_deref() == Some("Oma")).unwrap();
        assert_eq!(added.iban.as_deref(), Some(fixtures::SECOND_IBAN));
    }
}

#[test]
fn an_entry_is_changed_and_removed_after_a_look_at_the_list() {
    let mut app = App::new(bank());
    let entry = the_entry(&mut app);
    let read = app.mock.ledger().submissions(LIST);

    let result = app.send(&renamed(&entry, "Wohnung"));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!((app.mock.ledger().submissions(LIST), app.mock.ledger().submissions(CHANGE)), (read + 1, 1));
    assert_eq!(steps(&app), [Progress::LoggingIn, Progress::TrustedPayees, Progress::Order]);
    let changed = the_entry(&mut app);
    assert_eq!(changed, TrustedPayee { entry_name: Some("Wohnung".into()), ..entry });

    app.settle_all();
    let removed = app.send(&removal(&changed));
    assert_eq!(removed.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().submissions(REMOVE), 1);
    assert_eq!(entries(&mut app), []);
}

/// Every field counts, also where the bank would go by the id alone.
#[test]
fn an_entry_the_bank_lists_otherwise_now_is_left_alone() {
    let iban = fixtures::iban(fixtures::PAYEE_IBAN);
    let now = [
        vec![],
        vec![landlord("2")],
        vec![landlord("1").called("Garage")],
        vec![landlord("1").id_only()],
        vec![MockTrustedPayee::new("1", "Moritz Vermieter", iban).called("Miete")],
        vec![MockTrustedPayee::new("1", "Max Vermieter", fixtures::iban(fixtures::SECOND_IBAN)).called("Miete")],
        vec![landlord("1"), landlord("1").called("Garage")],
        vec![landlord("1"), landlord("1")],
    ];
    for payees in now {
        // Only version 1 of the list may name an entry by its id alone.
        let version = if payees.iter().any(|payee| payee.details().0.is_none()) { 1 } else { 2 };
        let mut app = App::new(bank().segment_versions(LIST, &[version]));
        let entry = the_entry(&mut app);
        for order in [renamed(&entry, "Wohnung"), removal(&entry)] {
            let prepared = app.prepare(&order).unwrap();
            let scenario = Scenario::new().sca(LIST, Sca::Exempt).segment_versions(LIST, &[version]);
            app.mock = MockBank::new(payees.iter().cloned().fold(scenario, Scenario::trusted_payee));

            let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

            let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{payees:?}: {result:?}") };
            assert_eq!(error.problem, Some(RequestProblem::ListedEntryChanged), "{payees:?}");
            assert_eq!((app.mock.ledger().submissions(LIST), app.executed()), (1, 0));
            assert_eq!(app.mock.ledger().submissions(CHANGE) + app.mock.ledger().submissions(REMOVE), 0);
            assert!(app.tracked().is_empty(), "nothing in doubt");
            assert_eq!(steps(&app), [Progress::LoggingIn, Progress::TrustedPayees], "the order never started");
        }
    }
}

/// Three TANs at most: for the login, for the list, for the order. The app
/// learns before each which one it is, so that only the last is shown as the
/// order's.
#[test]
fn each_tan_comes_with_the_step_it_is_for() {
    let (pin, tan) = (fixtures::PIN, fixtures::TAN);
    for remove in [false, true] {
        let scenario = Scenario::new().trusted_payee(landlord("1")).sca(LIST, Sca::Required);
        let mut app = App::new(scenario.login_sca(Sca::Required));
        let [entry] = app
            .run(
                |script| answers(script, &[pin, tan, tan]),
                |backend, op| backend.list_trusted_payees(op, &connection()),
            )
            .unwrap()
            .listing
            .orders
            .try_into()
            .unwrap();
        let order = if remove { removal(&entry) } else { renamed(&entry, "Wohnung") };
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, &[pin, tan, tan, tan]));

        assert_eq!(result.outcome, PaymentOutcome::Accepted);
        let [login, list, order] = [Progress::LoggingIn, Progress::TrustedPayees, Progress::Order].map(Some);
        assert_eq!(app.script.prompted_during(), [login, login, list, order], "the PIN, then the TANs");
    }
}

/// The bank may ask for two TANs: whoever gives up either sends nothing.
#[test]
fn without_either_tan_nothing_is_changed() {
    let (pin, tan, wrong) = (fixtures::PIN, fixtures::TAN, "000000");
    for (secrets, asked) in [(&[][..], 1), (&[pin], 2), (&[pin, wrong], 2), (&[pin, tan], 3), (&[pin, tan, wrong], 3)] {
        let mut app = App::new(Scenario::new().trusted_payee(landlord("1")).sca(LIST, Sca::Required));
        let entry = the_entry(&mut app);
        let order = removal(&entry);
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, secrets));

        match (secrets.len(), secrets.last() == Some(&wrong)) {
            (2, true) => assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{result:?}"),
            (_, true) => assert!(matches!(result.outcome, PaymentOutcome::Rejected { over_tan: true, .. })),
            _ => assert_eq!(result.outcome, PaymentOutcome::Cancelled, "{secrets:?}"),
        }
        let skippable = |prompt: &Prompt| prompt.is_skippable();
        assert_eq!(app.script.prompts().len(), asked, "{secrets:?}");
        assert!(!app.script.prompts().iter().any(skippable));
        assert_eq!(app.executed(), 0);
        assert!(app.tracked().is_empty(), "nothing in doubt");
        assert_eq!(the_entry(&mut app), entry);
    }
    let mut app = App::new(Scenario::new().trusted_payee(landlord("1")).sca(LIST, Sca::Required));
    let entry = the_entry(&mut app);
    let order = removal(&entry);
    let prepared = app.prepare(&order).unwrap();
    let result = app.submit(&order, &prepared, |script| answers(script, &[pin, tan, tan]));
    assert_eq!((result.outcome, entries(&mut app).len()), (PaymentOutcome::Accepted, 0));
}

/// The list lost on its way is certain: the order never left. The answer to
/// the order lost isn't.
#[test]
fn only_a_lost_answer_to_the_order_leaves_it_unknown() {
    let lost = || Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(bank());
    let entry = the_entry(&mut app);
    let order = removal(&entry);
    let prepared = app.prepare(&order).unwrap();
    app.mock = MockBank::new(bank().fault(At::Transaction(LIST), lost()));
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
    assert_eq!(error.kind, BankErrorKind::Network);
    assert_eq!(app.executed(), 0);
    assert!(app.tracked().is_empty());

    for (transaction, make) in [(ADD, None), (CHANGE, Some(true)), (REMOVE, Some(false))] {
        let mut app = App::new(bank().sca(transaction, Sca::Exempt).fault(At::Transaction(transaction), lost()));
        let entry = the_entry(&mut app);
        let order = match make {
            None => addition("Oma"),
            Some(true) => renamed(&entry, "Wohnung"),
            Some(false) => removal(&entry),
        };
        let result = app.send(&order);
        assert_eq!(result.outcome, PaymentOutcome::Unknown, "{transaction:?}");
        assert_eq!(app.mock.ledger().submissions(transaction), 1, "sent once");
        assert!(matches!(statuses(&app)[..], [(Some(5), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
    }
}

#[test]
fn a_refused_order_is_refused_with_the_banks_words() {
    let code = ReturnCode::new(9210).unwrap();
    let mut app = App::new(bank().reject(REMOVE, code, "Auftrag abgelehnt"));
    let entry = the_entry(&mut app);
    let result = app.send(&removal(&entry));
    let PaymentOutcome::Rejected { reason: Some(reason), over_tan: false } = &result.outcome else {
        panic!("{result:?}")
    };
    assert!(reason.contains("Auftrag abgelehnt"), "{reason}");

    let order = removal(&entry);
    let prepared = app.prepare(&order).unwrap();
    app.mock = MockBank::new(bank().reject(LIST, code, "Liste abgelehnt"));
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
    assert!(error.bank_message.as_ref().is_some_and(|text| text.contains("Liste abgelehnt")));
    assert_eq!(app.executed(), 0);
}

/// What the library keeps and what was reviewed must be the same order.
#[test]
fn another_order_than_the_one_reviewed_is_never_sent() {
    let mut app = App::new(bank().trusted_payee(landlord("2")));
    let [first, second] = entries(&mut app).try_into().unwrap();
    let orders = [
        addition("Oma"),
        addition("Opa"),
        renamed(&first, "Wohnung"),
        renamed(&second, "Wohnung"),
        removal(&first),
        removal(&second),
    ];
    let prepared: Vec<_> = orders.iter().map(|order| app.prepare(order).unwrap()).collect();
    let before = app.messages();
    for (index, order) in orders.iter().enumerate() {
        for other in (0..orders.len()).filter(|other| *other != index) {
            let mut exchanged = prepared[index].clone();
            exchanged.recipe.clone_from(&prepared[other].recipe);
            for reviewed in [&prepared[other], &exchanged] {
                let result = app.submit(order, reviewed, |_| {});
                assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{index} {other}");
            }
        }
    }
    let OrderRequest::TrustedPayee { order: what, .. } = removal(&first) else { unreachable!() };
    let other_reference = OrderRequest::TrustedPayee { order_ref: 6, order: what };
    let result = app.submit(&other_reference, &prepared[4], |_| {});
    assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)));
    assert_eq!((app.messages(), app.executed()), (before, 0));
}

/// Before the review, and nothing is done in another way instead.
#[test]
fn what_the_bank_doesnt_take_is_refused_before_the_review() {
    let mut app = App::new(bank().trusted_payee_changes(false, true, true));
    let entry = the_entry(&mut app);
    let before = app.messages();
    assert_eq!(app.prepare(&renamed(&entry, "Wohnung")).unwrap_err().kind, BankErrorKind::Unsupported);
    assert_eq!(app.messages(), before);

    for (transaction, order) in
        [(ADD, addition("Oma")), (CHANGE, renamed(&entry, "Wohnung")), (REMOVE, removal(&entry))]
    {
        let mut app = App::new(bank().not_offered(transaction));
        assert_eq!(app.prepare(&order).unwrap_err().kind, BankErrorKind::Unsupported, "{transaction:?}");
    }

    let bare = TrustedPayee { entry_name: None, name: None, iban: None, bic: None, ..entry };
    let mut app = App::new(bank().trusted_payee_removal(true, false));
    assert!(app.prepare(&removal(&bare)).is_err(), "a bank that wants the data needs a listed entry");
}

#[test]
fn the_services_are_reported_as_the_bank_offers_them() {
    const SERVICES: [BankService; 4] = [
        BankService::TrustedPayeeList,
        BankService::TrustedPayeeAddition,
        BankService::TrustedPayeeChange,
        BankService::TrustedPayeeRemoval,
    ];
    let offered = |scenario| {
        let mut app = App::new(scenario);
        let _ = list(&mut app);
        let services = app.report.as_ref().expect("a login report").services;
        SERVICES.map(|service| MoreServices::availability(Some(services), service) == Availability::Offered)
    };
    assert_eq!(offered(bank()), [true; 4]);
    for (index, transaction) in [LIST, ADD, CHANGE, REMOVE].into_iter().enumerate() {
        let mut expected = [true; 4];
        expected[index] = false;
        assert_eq!(offered(bank().not_offered(transaction)), expected, "{transaction:?}");
    }
    let nothing_changeable = bank().trusted_payee_changes(false, false, false);
    assert_eq!(offered(nothing_changeable), [true, true, false, true]);
}
