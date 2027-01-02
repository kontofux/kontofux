/* exemption_orders.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Exemption orders, through the backend the way the app runs it: listed, and
//! submitted, changed and deleted by orders that are prepared, reviewed and
//! sent, against the library's mock bank (never the network, never a real
//! bank). Before a change or deletion is sent the list is read again: an order
//! that isn't exactly as the user saw it is left alone.

mod support;

use kontofux_banking::{
    BankBackend, BankError, BankErrorKind, Event, HeldListing, OrderKind, OrderRequest, PaymentOutcome, Progress,
    RequestProblem,
};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{Amount, Decimal, MaritalStatus as BankStatus, SegmentId};
use kontofux_fints_testkit::bank::{At, Fault, MockBank, MockExemptionOrder, Reshape, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{
    listed_times, Availability, BankService, Currency, Date, ExemptionChange, ExemptionDetails, ExemptionPlace,
    HeldExemptionOrder, ListedExemptionOrder, MaritalStatus, Money, MoreServices, TrackedStatus,
};

use crate::support::app::{answers, connection, statuses, tracked, App};

const LIST: Transaction = Transaction::ExemptionOrders;
const CREATE: Transaction = Transaction::CreateExemptionOrder;
const CHANGE: Transaction = Transaction::ChangeExemptionOrder;
const DELETE: Transaction = Transaction::DeleteExemptionOrder;

/// The testkit's dates are of this year.
fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn money(euros: i64) -> Money {
    Money::from_minor(euros * 100, Currency::EUR)
}

fn held(id: &str) -> MockExemptionOrder {
    MockExemptionOrder::new(id, fixtures::euros(40_000), fixtures::date(1, 1)).used(fixtures::euros(10_000))
}

/// A bank with one order that asks no TAN for the list, and one for orders.
fn bank() -> Scenario {
    Scenario::new().exemption_order(held("1")).sca(LIST, Sca::Exempt)
}

fn list(app: &mut App) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
    app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN]),
        |backend, op| backend.list_exemption_orders(op, &connection()),
    )
}

fn entries(app: &mut App) -> Vec<ListedExemptionOrder> {
    let listing = list(app).unwrap();
    assert_eq!((listing.cut_short, listing.left_out), (false, 0));
    listing.orders
}

fn the_order(app: &mut App) -> HeldExemptionOrder {
    entries(app)[0].held().unwrap()
}

fn details(euros: i64) -> ExemptionDetails {
    ExemptionDetails {
        amount: money(euros),
        valid_from: day(1, 1),
        valid_to: None,
        marital_status: MaritalStatus::Single,
        partner_consent: false,
    }
}

fn joint(euros: i64) -> ExemptionDetails {
    ExemptionDetails { marital_status: MaritalStatus::MarriedJointly, partner_consent: true, ..details(euros) }
}

fn creation(details: ExemptionDetails) -> OrderRequest {
    OrderRequest::Exemption { order_ref: 5, order: ExemptionChange::Create(details), listed_times: 0 }
}

fn changed(held: &HeldExemptionOrder, details: ExemptionDetails) -> OrderRequest {
    let order = ExemptionChange::Change { held: held.clone(), details };
    OrderRequest::Exemption { order_ref: 5, order, listed_times: 1 }
}

fn deletion(held: &HeldExemptionOrder) -> OrderRequest {
    let order = ExemptionChange::Delete { held: held.clone(), partner_consent: false };
    OrderRequest::Exemption { order_ref: 5, order, listed_times: 1 }
}

fn steps(app: &App) -> Vec<Progress> {
    let step = |event| if let Event::Progress(step) = event { Some(step) } else { None };
    app.script.events().into_iter().filter_map(step).collect()
}

#[test]
fn the_list_says_what_the_bank_says() {
    let partners = held("2")
        .until(fixtures::date(12, 31))
        .submitted(fixtures::date(1, 2))
        .marital_status(Some(BankStatus::MarriedJointly));
    let scenario = bank()
        .exemption_order(partners)
        .exemption_order(held("3").marital_status(None).without_listed_id())
        .exemption_order(MockExemptionOrder::certificate("4", fixtures::date(1, 1)));
    let orders = entries(&mut App::new(scenario));
    let [single, joint, unnamed, certificate] = orders.as_slice() else { panic!("{}", orders.len()) };
    assert!(single.says(&details(400)) && !single.certificate);
    assert_eq!((single.used, single.place), (Some(money(100)), ExemptionPlace::LoginBank));
    assert_eq!(joint.marital_status, Some(MaritalStatus::MarriedJointly));
    assert_eq!((joint.valid_to, joint.submitted), (Some(day(12, 31)), Some(day(1, 2))));
    assert!(unnamed.held().is_none() && unnamed.marital_status.is_none(), "without an id no order can name it");
    assert!(certificate.certificate && certificate.held().is_none() && certificate.amount.is_none());

    assert_eq!(entries(&mut App::new(Scenario::new())), []);
    let refused = list(&mut App::new(bank().not_offered(LIST))).unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::Unsupported);
}

/// An older version of the list names neither an id nor a marital status.
#[test]
fn an_old_list_is_shown_but_nothing_on_it_can_be_changed() {
    let orders = entries(&mut App::new(bank().segment_versions(LIST, &[2])));
    let [order] = orders.as_slice() else { panic!("{}", orders.len()) };
    assert_eq!((order.amount, order.valid_to), (Some(money(400)), Some(day(12, 31))));
    assert!(order.id.is_none() && order.held().is_none());
}

#[test]
fn an_institution_of_the_group_is_named() {
    let scenario = bank()
        .exemption_institutions(&[(1, "Hausbank"), (2, "Fondsgesellschaft")])
        .exemption_order(held("2").at_institution(2));
    let orders = entries(&mut App::new(scenario));
    let names: Vec<Option<&str>> = orders.iter().map(|order| order.institution.as_deref()).collect();
    assert_eq!(names, [None, Some("Fondsgesellschaft")]);
}

/// The bank with one order, whose bank code it lists as `listed`.
fn bank_listing(listed: &str) -> Scenario {
    let find = format!("+280:{}++", fixtures::BANK_CODE).into_bytes();
    let segment = SegmentId::from_static("HIFRD");
    let edit = Reshape::Bytes { segment, find, replace: format!("+{listed}++").into_bytes() };
    bank().reshape(At::Transaction(LIST), [edit])
}

/// Nothing is ordered where nobody can tell which institution would get it.
#[test]
fn where_an_order_is_held_is_told_apart() {
    for (listed, place, bank_code) in [
        (format!("280:{}", fixtures::BANK_CODE), ExemptionPlace::LoginBank, Some(fixtures::BANK_CODE)),
        (String::new(), ExemptionPlace::LoginBank, None),
        ("280:10020030".into(), ExemptionPlace::OtherInstitution, Some("10020030")),
        ("040:12000".into(), ExemptionPlace::Unclear, None),
        ("280:1234567X".into(), ExemptionPlace::Unclear, None),
    ] {
        let order = entries(&mut App::new(bank_listing(&listed))).remove(0);
        assert_eq!((order.place, order.bank_code.as_deref()), (place, bank_code), "{listed}");
        assert_eq!(order.held().is_none(), place == ExemptionPlace::Unclear, "{listed}");
    }
}

/// An order on an entry of another institution names that one, and isn't sent
/// if the entry turns out to be another's.
#[test]
fn an_order_goes_to_the_institution_that_holds_the_entry() {
    let mut app = App::new(bank_listing("280:10020030"));
    let order = deletion(&the_order(&mut app));
    let prepared = app.prepare(&order).unwrap();
    for (now, sent) in [("280:10020030", true), ("280:10020040", false), ("", false)] {
        // The mock lists an entry of another institution once.
        app.mock = MockBank::new(bank_listing(now));

        let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

        let ledger = app.mock.ledger();
        if sent {
            assert_eq!(result.outcome, PaymentOutcome::Accepted, "{result:?}");
            assert!(String::from_utf8_lossy(ledger.sent("HKFRL")[0]).contains("280:10020030"));
        } else {
            let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
            assert_eq!(error.problem, Some(RequestProblem::ListedEntryChanged), "{now}");
            assert!(ledger.sent("HKFRL").is_empty());
        }
    }
}

#[test]
fn an_order_is_submitted_as_reviewed() {
    for declared in [details(250), joint(0), ExemptionDetails { valid_to: Some(day(12, 31)), ..joint(300) }] {
        let mut app = App::new(bank());
        let order = creation(declared.clone());
        let before = app.messages();

        let prepared = app.prepare(&order).unwrap();

        assert_eq!(app.messages(), before, "preparing sends nothing");
        let OrderRequest::Exemption { order: what, .. } = &order else { unreachable!() };
        assert!(prepared.summary.kind == OrderKind::Exemption(what.clone().into()));
        assert_eq!(prepared.summary.amount, declared.amount);
        assert!(prepared.summary.payee_name.is_empty() && prepared.summary.payee_iban.is_empty());
        assert_eq!((&prepared.summary.account_iban, prepared.summary.ordering_name.as_str()), (&None, ""));

        let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

        assert_eq!((result.order_ref, result.outcome), (5, PaymentOutcome::Accepted));
        assert_eq!((app.mock.ledger().submissions(CREATE), app.mock.ledger().submissions(LIST)), (1, 0));
        assert_eq!(steps(&app), [Progress::LoggingIn, Progress::Order], "nothing is read first");
        assert_eq!(statuses(&app), [tracked(5, TrackedStatus::Accepted)]);
        let listed = entries(&mut app);
        assert!(listed.iter().any(|entry| what.is_shown_by(entry)), "the next list shows it");
    }
}

/// The switch is what the bank is told: without it nothing is even prepared.
#[test]
fn the_partners_agreement_is_never_made_up() {
    let mut app = App::new(bank().exemption_order(held("2").marital_status(Some(BankStatus::MarriedJointly))));
    let orders = entries(&mut app);
    let partners = orders[1].held().unwrap();
    let before = app.messages();
    let without = |details| ExemptionDetails { partner_consent: false, ..details };
    for order in [creation(without(joint(1))), changed(&partners, without(joint(1))), deletion(&partners)] {
        assert_eq!(app.prepare(&order).unwrap_err().kind, BankErrorKind::InvalidRequest);
    }
    // Nor is one told where there is no partner.
    let single = ExemptionDetails { partner_consent: true, ..details(1) };
    assert!(app.prepare(&creation(single)).is_err());
    assert_eq!(app.messages(), before);

    let agreed = ExemptionChange::Delete { held: partners, partner_consent: true };
    let result = app.send(&OrderRequest::Exemption { order_ref: 5, order: agreed, listed_times: 1 });
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
}

#[test]
fn an_order_is_changed_and_deleted_after_a_look_at_the_list() {
    let mut app = App::new(bank());
    let held = the_order(&mut app);
    let read = app.mock.ledger().submissions(LIST);
    let order = changed(&held, joint(200));

    let result = app.send(&order);

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!((app.mock.ledger().submissions(LIST), app.mock.ledger().submissions(CHANGE)), (read + 1, 1));
    assert_eq!(steps(&app), [Progress::LoggingIn, Progress::ExemptionOrders, Progress::Order]);
    let now = the_order(&mut app);
    assert_eq!((now.amount, now.marital_status), (money(200), Some(MaritalStatus::MarriedJointly)));

    app.settle_all();
    let gone = ExemptionChange::Delete { held: now, partner_consent: true };
    let deleted = app.send(&OrderRequest::Exemption { order_ref: 5, order: gone, listed_times: 1 });
    assert_eq!(deleted.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().submissions(DELETE), 1);
    assert_eq!(entries(&mut app), []);
}

/// A bank that lists no marital status is told the user's.
#[test]
fn a_status_the_bank_doesnt_list_is_the_users() {
    let mut app = App::new(Scenario::new().exemption_order(held("1").marital_status(None)).sca(LIST, Sca::Exempt));
    let held = the_order(&mut app);
    assert_eq!(held.marital_status, None);
    assert!(app.prepare(&deletion(&held)).is_err(), "the bank must be told one");
    let told = HeldExemptionOrder { marital_status: Some(MaritalStatus::Widowed), ..held };
    assert_eq!(app.send(&deletion(&told)).outcome, PaymentOutcome::Accepted);
}

/// Every field counts, and how many entries the order has, also where the
/// bank would go by the id alone.
#[test]
fn an_order_the_bank_lists_otherwise_now_is_left_alone() {
    let other_amount = MockExemptionOrder::new("1", fixtures::euros(39_900), fixtures::date(1, 1));
    let other_start = MockExemptionOrder::new("1", fixtures::euros(40_000), fixtures::date(1, 2));
    for now in [
        vec![],
        vec![held("2")],
        vec![held("1").without_listed_id()],
        vec![other_amount],
        vec![other_start],
        vec![held("1").until(fixtures::date(12, 31))],
        vec![held("1").marital_status(Some(BankStatus::Widowed))],
        vec![held("1").submitted(fixtures::date(1, 2))],
        vec![held("1"), held("1").until(fixtures::date(2, 1))],
        vec![held("1"), held("1")],
    ] {
        let mut app = App::new(bank());
        let held = the_order(&mut app);
        for order in [changed(&held, details(200)), deletion(&held)] {
            let prepared = app.prepare(&order).unwrap();
            let scenario = Scenario::new().sca(LIST, Sca::Exempt);
            app.mock = MockBank::new(now.iter().cloned().fold(scenario, Scenario::exemption_order));

            let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

            let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{now:?}: {result:?}") };
            assert_eq!(error.problem, Some(RequestProblem::ListedEntryChanged), "{now:?}");
            assert_eq!((app.mock.ledger().submissions(LIST), app.executed()), (1, 0));
            assert_eq!(app.mock.ledger().submissions(CHANGE) + app.mock.ledger().submissions(DELETE), 0);
            assert!(app.tracked().is_empty(), "nothing in doubt");
            assert_eq!(steps(&app), [Progress::LoggingIn, Progress::ExemptionOrders], "the order never started");
        }
    }
}

/// Income paid since the user saw the list changes nothing about the order.
#[test]
fn what_was_used_meanwhile_doesnt_matter() {
    let mut app = App::new(bank());
    let held_then = the_order(&mut app);
    let order = changed(&held_then, details(300));
    let prepared = app.prepare(&order).unwrap();
    app.mock =
        MockBank::new(Scenario::new().sca(LIST, Sca::Exempt).exemption_order(held("1").used(fixtures::euros(25_000))));
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
}

/// An order listed for two years is one: sent for both, if the user saw both.
#[test]
fn all_entries_of_an_order_go_together() {
    let two = || bank().exemption_order(held("1").until(fixtures::date(1, 31)));
    for (times, sent) in [(2, true), (1, false), (3, false)] {
        let mut app = App::new(two());
        let listed = entries(&mut app);
        let held = listed[0].held().unwrap();
        assert_eq!(listed_times(&listed, &held), 2);
        let change = ExemptionChange::Change { held, details: details(300) };
        let result = app.send(&OrderRequest::Exemption { order_ref: 5, order: change, listed_times: times });
        assert_eq!(result.outcome == PaymentOutcome::Accepted, sent, "{times}");
        assert_eq!(app.mock.ledger().submissions(CHANGE), u32::from(sent) as _);
    }
}

/// An entry the app can't represent isn't in the list, but the bank would change
/// it, too, and it may say what holds now: nothing of its order can be ordered,
/// rather than always fail in the check before sending.
#[test]
fn an_order_with_an_entry_nobody_can_read_has_to_be_left_alone() {
    let odd = Amount { value: Decimal::new(4_000_001, 4).unwrap(), ..fixtures::euros(0) };
    let unread = |id: &str| MockExemptionOrder::new(id, odd, fixtures::date(1, 1)).until(fixtures::date(1, 31));
    let scenario = bank().exemption_order(held("2")).exemption_order(held("3"));
    let scenario = scenario.exemption_order(unread("1")).exemption_order(unread("4"));
    let mut app = App::new(scenario);

    let listing = list(&mut app).unwrap();

    assert_eq!((listing.orders.len(), listing.cut_short, listing.left_out), (3, false, 2));
    let marked: Vec<_> = listing.orders.iter().map(|order| (order.has_unread_entry, order.held().is_some())).collect();
    assert_eq!(marked, [(true, false), (false, true), (false, true)], "the other orders stay as they are");
    assert_eq!(listing.orders[0].amount, Some(money(400)), "still shown");

    // Should the app order it all the same, the check before sending is as
    // strict as ever.
    let alone = ListedExemptionOrder { has_unread_entry: false, ..listing.orders[0].clone() };
    let result = app.send(&deletion(&alone.held().unwrap()));
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
    assert_eq!(error.problem, Some(RequestProblem::ListedEntryChanged));
    assert_eq!(app.mock.ledger().submissions(DELETE), 0);
}

/// Another institution may use the same id: its order is another one.
#[test]
fn an_order_with_the_same_id_elsewhere_is_another_one() {
    let entry = |bank: &str| format!("+280:{bank}++F+20260101+20260131+").into_bytes();
    let (find, replace) = (entry(fixtures::BANK_CODE), entry("10020030"));
    let elsewhere = Reshape::Bytes { segment: SegmentId::from_static("HIFRD"), find, replace };
    let scenario = bank().exemption_order(held("1").until(fixtures::date(1, 31)));
    let scenario = scenario.reshape(At::Transaction(LIST), [elsewhere]);
    let mut app = App::new(scenario.clone());
    let listed = entries(&mut app);
    let banks: Vec<_> = listed.iter().map(|order| order.bank_code.as_deref()).collect();
    assert_eq!(banks, [Some(fixtures::BANK_CODE), Some("10020030")]);
    let own = listed[0].held().unwrap();
    assert_eq!(listed_times(&listed, &own), 1);

    let order = changed(&own, details(300));
    let prepared = app.prepare(&order).unwrap();
    // The mock lists an entry of another institution once.
    app.mock = MockBank::new(scenario);

    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().submissions(CHANGE), 1);
}

/// The app learns before each TAN which one it is.
#[test]
fn each_tan_comes_with_the_step_it_is_for() {
    let (pin, tan) = (fixtures::PIN, fixtures::TAN);
    let scenario = Scenario::new().exemption_order(held("1")).sca(LIST, Sca::Required).login_sca(Sca::Required);
    let mut app = App::new(scenario);
    let orders = app
        .run(|script| answers(script, &[pin, tan, tan]), |backend, op| backend.list_exemption_orders(op, &connection()))
        .unwrap()
        .orders;
    let order = deletion(&orders[0].held().unwrap());
    let prepared = app.prepare(&order).unwrap();
    let result = app.submit(&order, &prepared, |script| answers(script, &[pin, tan, tan, tan]));
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    let [login, list, order] = [Progress::LoggingIn, Progress::ExemptionOrders, Progress::Order].map(Some);
    assert_eq!(app.script.prompted_during(), [login, login, list, order], "the PIN, then the TANs");
}

/// Whoever gives up either TAN sends nothing.
#[test]
fn without_either_tan_nothing_is_changed() {
    let (pin, tan, wrong) = (fixtures::PIN, fixtures::TAN, "000000");
    for secrets in [&[][..], &[pin], &[pin, wrong], &[pin, tan], &[pin, tan, wrong]] {
        let mut app = App::new(Scenario::new().exemption_order(held("1")).sca(LIST, Sca::Required));
        let held = the_order(&mut app);
        let order = deletion(&held);
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, secrets));

        match (secrets.len(), secrets.last() == Some(&wrong)) {
            (2, true) => assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{result:?}"),
            (_, true) => assert!(matches!(result.outcome, PaymentOutcome::Rejected { over_tan: true, .. })),
            _ => assert_eq!(result.outcome, PaymentOutcome::Cancelled, "{secrets:?}"),
        }
        assert_eq!(app.executed(), 0);
        assert!(app.tracked().is_empty(), "nothing in doubt");
        assert_eq!(the_order(&mut app), held);
    }
}

/// The list lost on its way is certain: the order never left. The answer to
/// the order lost isn't, and it isn't sent again.
#[test]
fn only_a_lost_answer_to_the_order_leaves_it_unknown() {
    let lost = || Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(bank());
    let order = deletion(&the_order(&mut app));
    let prepared = app.prepare(&order).unwrap();
    app.mock = MockBank::new(bank().fault(At::Transaction(LIST), lost()));
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("{result:?}") };
    assert_eq!((error.kind, app.executed()), (BankErrorKind::Network, 0));
    assert!(app.tracked().is_empty());

    for transaction in [CREATE, CHANGE, DELETE] {
        let mut app = App::new(bank().sca(transaction, Sca::Exempt).fault(At::Transaction(transaction), lost()));
        let held = the_order(&mut app);
        let order = match transaction {
            CREATE => creation(details(1)),
            CHANGE => changed(&held, details(200)),
            _ => deletion(&held),
        };
        let result = app.send(&order);
        assert_eq!(result.outcome, PaymentOutcome::Unknown, "{transaction:?}");
        assert_eq!(app.mock.ledger().submissions(transaction), 1, "sent once");
        assert!(matches!(statuses(&app)[..], [(Some(5), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
    }
}

/// An amount below what was used is the bank's to judge.
#[test]
fn a_refused_order_is_refused_with_the_banks_words() {
    let mut app = App::new(bank());
    let held = the_order(&mut app);
    let result = app.send(&changed(&held, details(99)));
    let PaymentOutcome::Rejected { reason: Some(reason), over_tan: false } = &result.outcome else {
        panic!("{result:?}")
    };
    assert!(reason.contains("bereits in Anspruch genommen"), "{reason}");
    assert_eq!(the_order(&mut app), held);
}

#[test]
fn only_the_order_that_was_reviewed_is_sent() {
    let mut app = App::new(bank().exemption_order(held("2")));
    let orders: Vec<HeldExemptionOrder> = entries(&mut app).iter().map(|entry| entry.held().unwrap()).collect();
    let requests = [
        creation(joint(1)),
        creation(details(1)),
        changed(&orders[0], joint(1)),
        changed(&orders[1], joint(1)),
        deletion(&orders[0]),
        deletion(&orders[1]),
    ];
    let prepared: Vec<_> = requests.iter().map(|order| app.prepare(order).unwrap()).collect();
    let before = app.messages();
    for (index, order) in requests.iter().enumerate() {
        for (_, other) in prepared.iter().enumerate().filter(|(other, _)| *other != index) {
            let result = app.submit(order, other, |_| {});
            assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)));
            // Nor what was shown with another order's bytes.
            let mut mixed = prepared[index].clone();
            mixed.recipe.clone_from(&other.recipe);
            let result = app.submit(order, &mixed, |_| {});
            assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)));
        }
    }
    assert_eq!((app.messages(), app.executed()), (before, 0));
}

/// Before the review, and nothing is done in another way instead.
#[test]
fn what_the_bank_doesnt_take_is_refused_before_the_review() {
    let held = the_order(&mut App::new(bank()));
    for (transaction, order) in
        [(CREATE, creation(details(1))), (CHANGE, changed(&held, details(1))), (DELETE, deletion(&held))]
    {
        let mut app = App::new(bank().not_offered(transaction));
        assert_eq!(app.prepare(&order).unwrap_err().kind, BankErrorKind::Unsupported, "{transaction:?}");
    }
}

#[test]
fn the_services_are_reported_as_the_bank_offers_them() {
    const SERVICES: [BankService; 4] = [
        BankService::ExemptionOrderList,
        BankService::ExemptionOrderCreation,
        BankService::ExemptionOrderChange,
        BankService::ExemptionOrderRemoval,
    ];
    let offered = |scenario| {
        let mut app = App::new(scenario);
        let _ = list(&mut app);
        let services = app.report.as_ref().expect("a login report").services;
        SERVICES.map(|service| MoreServices::availability(Some(services), service) == Availability::Offered)
    };
    assert_eq!(offered(bank()), [true; 4]);
    for (index, transaction) in [LIST, CREATE, CHANGE, DELETE].into_iter().enumerate() {
        let mut expected = [true; 4];
        expected[index] = false;
        assert_eq!(offered(bank().not_offered(transaction)), expected, "{transaction:?}");
    }
}
