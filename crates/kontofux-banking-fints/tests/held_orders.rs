/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Standing orders and transfers on a later date through the backend the
//! way the app runs them: listed, then created, changed, suspended or
//! deleted through prepare, review and submit, one operation each, against
//! the library's mock bank (never the network, never a real bank).
//!
//! Money safety first: every point where such an order can fail is tested
//! for what the app is told and what the bank holds. An order whose
//! outcome is open is never reported as failed or done, stays in the
//! backend's record until the app settles it, and is never sent twice.

mod support;

use kontofux_banking::types::AccountRef;
use kontofux_banking::{
    BankBackend, BankError, BankErrorKind, Event, HeldListing, LeftOut, OrderKind, OrderRequest, PaymentKind,
    PaymentOutcome, PaymentRequest, PreparedOrder, RequestProblem, StandingOrderRequest,
};
use kontofux_banking_fints::held_ref::HELD_REF_PREFIX;
use kontofux_banking_fints::mapping::bank_date;
use kontofux_fints_banking::ops::StandingOrderSchedule as BankSchedule;
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{ReturnCode, SegmentId};
use kontofux_fints_testkit::bank::{At, Fault, MockStandingOrder, Reshape, Scenario, Target, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{
    Availability, Currency, Date, DoubtReason, ListedStandingOrder, ListedSuspension, ListedTransfer, Money,
    StandingOrderPeriod, StandingOrderSchedule, StandingOrderSuspension, TrackedStatus,
};

use crate::support::app::{answers, connection, not_sent_kind, statuses, today, tracked, App};

/// The first execution of the mock bank's standing orders: within its
/// lead days (1 to 360).
fn first_day() -> Date {
    execution_day(20)
}

/// The date in `days` days, or up to three days earlier: a day every month
/// has (31 is no execution day, so the tests would fail whenever it came
/// up).
fn execution_day(days: i64) -> Date {
    let date = today().add_days(days);
    Date::new(date.year(), date.month(), date.day().min(28)).unwrap()
}

fn bank_schedule(first: Date, day: u8) -> BankSchedule {
    BankSchedule::monthly(bank_date(first).unwrap(), 1, day).unwrap()
}

/// A standing order the bank holds: 750 € monthly to the mock payee.
fn rent(order_id: &str) -> MockStandingOrder {
    let first = first_day();
    let day = u8::try_from(first.day()).unwrap();
    MockStandingOrder::new(
        fixtures::iban(fixtures::IBAN),
        order_id,
        fixtures::listed_transfer_document(75_000, "KFX-RENT", "Miete", None),
        bank_schedule(first, day),
    )
}

fn account() -> AccountRef {
    AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() }
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn listed_standing_orders(app: &mut App) -> Result<HeldListing<ListedStandingOrder>, BankError> {
    app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN]),
        |backend, op| backend.list_standing_orders(op, &connection(), &account()),
    )
}

/// The standing orders of a list that isn't cut short.
fn list_standing_orders(app: &mut App) -> Result<Vec<ListedStandingOrder>, BankError> {
    let listing = listed_standing_orders(app)?;
    assert!(!listing.cut_short);
    Ok(listing.orders)
}

/// The transfers of a list with every one of them.
fn list_scheduled_transfers(app: &mut App) -> Result<Vec<ListedTransfer>, BankError> {
    let listing = app.run(
        |script| answers(script, &[fixtures::PIN, fixtures::TAN]),
        |backend, op| backend.list_scheduled_transfers(op, &connection(), &account()),
    )?;
    assert_eq!((listing.cut_short, listing.left_out), (false, 0));
    Ok(listing.orders)
}

/// The one standing order the bank lists.
fn the_standing_order(app: &mut App) -> ListedStandingOrder {
    let listed = list_standing_orders(app).unwrap();
    let [order] = listed.as_slice() else { panic!("{listed:?}") };
    order.clone()
}

/// A new standing order: 120 € monthly from `first` on its day.
fn new_standing_order(order_ref: u64, first: Date) -> StandingOrderRequest {
    StandingOrderRequest {
        order_ref,
        account: account(),
        payee_name: fixtures::PAYEE.into(),
        payee_iban: fixtures::PAYEE_IBAN.into(),
        payee_bic: None,
        amount: eur(12_000),
        purpose: "Sparplan".into(),
        end_to_end_reference: format!("KFX-STO-{order_ref}"),
        schedule: StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: u8::try_from(first.day()).unwrap(),
            first_execution: Some(first),
            last_execution: None,
        },
    }
}

/// `listed` changed to `amount` from its next execution, keeping
/// everything else.
fn changed(listed: &ListedStandingOrder, order_ref: u64, amount: Money) -> OrderRequest {
    changed_from(listed, order_ref, amount, None)
}

/// `listed` changed to `amount` from `effective` on.
fn changed_from(listed: &ListedStandingOrder, order_ref: u64, amount: Money, effective: Option<Date>) -> OrderRequest {
    let held = listed.held().expect("the backend's reference");
    let payment = &held.payment;
    OrderRequest::ChangeStandingOrder {
        order: StandingOrderRequest {
            order_ref,
            account: account(),
            payee_name: payment.payee_name.clone(),
            payee_iban: payment.payee_iban.clone(),
            payee_bic: payment.payee_bic.clone(),
            amount,
            purpose: payment.purpose.clone(),
            end_to_end_reference: payment.end_to_end_reference.clone().unwrap_or_else(|| "KFX-RENT".into()),
            schedule: held.schedule.clone(),
        },
        held,
        effective,
    }
}

fn deletion(listed: &ListedStandingOrder, order_ref: u64) -> OrderRequest {
    deletion_from(listed, order_ref, None)
}

fn deletion_from(listed: &ListedStandingOrder, order_ref: u64, effective: Option<Date>) -> OrderRequest {
    OrderRequest::DeleteStandingOrder { order_ref, account: account(), held: listed.held().unwrap(), effective }
}

/// The listed order's first execution: a day it is executed on, within
/// the bank's lead days.
fn its_first_execution(listed: &ListedStandingOrder) -> Date {
    listed.schedule.first_execution.unwrap()
}

fn hkcdb_sent(app: &App) -> usize {
    app.mock.ledger().sent("HKCDB").len()
}

fn executed(app: &App, transaction: Transaction) -> usize {
    app.mock.ledger().executed().iter().filter(|order| order.transaction() == transaction).count()
}

// -- Listing -------------------------------------------------------------------

#[test]
fn standing_orders_are_listed_across_pages_with_what_they_pay() {
    let scenario =
        Scenario::new().standing_order(rent("STO-1")).standing_order(rent("STO-2")).standing_order(rent("STO-3"));
    let mut app = App::new(scenario.standing_orders_per_page(2));

    let listed = list_standing_orders(&mut app).unwrap();

    assert_eq!(listed.len(), 3, "every page");
    let order = &listed[0];
    assert!(order.backend_ref.as_deref().is_some_and(|reference| reference.starts_with(HELD_REF_PREFIX)));
    assert_eq!((order.payment.payee_name.as_str(), order.payment.amount), (fixtures::PAYEE, eur(75_000)));
    assert_eq!(order.payment.payee_iban, fixtures::PAYEE_IBAN);
    assert_eq!(order.payment.end_to_end_reference.as_deref(), Some("KFX-RENT"));
    assert_eq!(order.schedule.period, StandingOrderPeriod::Monthly);
    assert!(order.schedule.first_execution.is_some());
    assert_eq!(
        (order.change, order.suspend, order.delete),
        (Availability::Offered, Availability::Offered, Availability::Offered)
    );
    assert!(order.suspension.is_none());
}

#[test]
fn an_order_kontofux_cant_read_is_left_out_with_a_warning() {
    let unreadable = MockStandingOrder::new(
        fixtures::iban(fixtures::IBAN),
        "STO-X",
        kontofux_fints_banking::ops::SepaDocument::new(fixtures::pain_001(), b"<Document/>".to_vec()),
        bank_schedule(first_day(), 1),
    );
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).standing_order(unreadable));

    let listed = listed_standing_orders(&mut app).unwrap();

    assert_eq!((listed.orders.len(), listed.left_out), (1, 1));
    assert!(!listed.cut_short, "every page came");
    // Worded by the app, in the user's language.
    assert_eq!(left_out(&app), [LeftOut::UnreadableOrders { count: 1 }]);
}

/// The kinds of missing orders are told apart: only a list the bank cut may
/// hide orders nobody can name.
#[test]
fn a_list_the_bank_cut_is_told_from_one_with_unreadable_orders() {
    let hkcdb = SegmentId::from_static("HKCDB");
    let cut = Reshape::add(Target::Segment(hkcdb), ReturnCode::TOUCHDOWN);
    let scenario = Scenario::new().standing_order(rent("STO-1"));
    let mut app = App::new(scenario.reshape(At::Transaction(Transaction::StandingOrders), [cut]));

    let listed = listed_standing_orders(&mut app).unwrap();

    assert_eq!((listed.orders.len(), listed.cut_short, listed.left_out), (1, true, 0), "what was read is shown");
    assert_eq!(left_out(&app), [LeftOut::OrdersCutShort]);
}

/// What the app was told is missing.
fn left_out(app: &App) -> Vec<LeftOut> {
    let events = app.script.events().into_iter();
    events.filter_map(|event| if let Event::LeftOut(what) = event { Some(what) } else { None }).collect()
}

#[test]
fn a_bank_that_doesnt_list_standing_orders_says_so_and_offers_nothing() {
    let scenario =
        Scenario::new().not_offered(Transaction::StandingOrders).not_offered(Transaction::CreateStandingOrder);
    let mut app = App::new(scenario);

    let refused = list_standing_orders(&mut app).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::Unsupported);
    let report = app.report.clone().expect("a login report");
    let services = report.accounts.iter().find(|a| a.account.iban.as_deref() == Some(fixtures::IBAN)).unwrap();
    assert_eq!(services.services.standing_orders, Availability::NotOffered, "the app hides standing orders");
    assert_eq!(services.services.standing_order_changes, Availability::NotOffered);
    assert!(services.services.standing_order_change_rules.is_none());
}

// -- Creating ------------------------------------------------------------------

#[test]
fn a_standing_order_is_reviewed_sent_and_then_listed() {
    let mut app = App::new(Scenario::new());
    let order = OrderRequest::StandingOrder(new_standing_order(7, first_day()));
    let set_up = app.messages();

    let prepared = app.prepare(&order).unwrap();

    assert!(
        matches!(&prepared.summary.kind, OrderKind::StandingOrder(schedule) if schedule.first_execution == Some(first_day()))
    );
    assert_eq!(app.messages(), set_up, "preparing sends nothing");
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(executed(&app, Transaction::CreateStandingOrder), 1);
    assert_eq!(statuses(&app), [tracked(7, TrackedStatus::Accepted)]);
    let listed = the_standing_order(&mut app);
    assert_eq!((listed.payment.amount, listed.payment.purpose.as_str()), (eur(12_000), "Sparplan"));
}

#[test]
fn a_first_execution_outside_the_lead_days_is_refused_before_review() {
    let mut app = App::new(Scenario::new());
    let set_up = app.messages();

    let refused = app.prepare(&OrderRequest::StandingOrder(new_standing_order(1, execution_day(400)))).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
    assert!(matches!(refused.problem, Some(RequestProblem::ExecutionDateNotAllowed { .. })), "{refused:?}");
    assert_eq!(app.messages(), set_up);
}

#[test]
fn a_new_standing_order_whose_answer_is_lost_is_in_doubt_and_never_sent_twice() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let mut app = App::new(Scenario::new().fault(At::Transaction(Transaction::CreateStandingOrder), lost));

    let result = app.send(&OrderRequest::StandingOrder(new_standing_order(3, first_day())));

    assert_eq!(result.outcome, PaymentOutcome::Unknown, "never 'failed' or 'set up'");
    assert_eq!(statuses(&app), [tracked(3, TrackedStatus::InDoubt(DoubtReason::NoAnswer))]);
    app.settle_all();
    list_standing_orders(&mut app).unwrap();
    assert!(app.tracked().is_empty());
    assert_eq!(app.mock.ledger().submissions(Transaction::CreateStandingOrder), 1);
}

#[test]
fn a_new_standing_order_is_not_sent_when_its_intent_cant_be_stored() {
    let mut app = App::new(Scenario::new());
    let order = OrderRequest::StandingOrder(new_standing_order(4, first_day()));
    let prepared = app.prepare(&order).unwrap();

    let result = app.submit(&order, &prepared, |script| {
        answers(script, &[fixtures::PIN]);
        script.refuse_checkpoint();
    });

    assert_eq!(not_sent_kind(&result), BankErrorKind::NotSaved);
    assert_eq!(app.mock.ledger().submissions(Transaction::CreateStandingOrder), 0);
    assert!(app.tracked().is_empty());
}

// -- Changing ------------------------------------------------------------------

#[test]
fn a_change_is_addressed_by_the_orders_id_and_sent_as_reviewed() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let listings = hkcdb_sent(&app);
    let order = changed(&listed, 5, eur(78_000));

    let prepared = app.prepare(&order).unwrap();
    assert!(matches!(prepared.summary.kind, OrderKind::ChangeStandingOrder { effective: None, .. }));
    assert_eq!(prepared.summary.amount, eur(78_000));
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(hkcdb_sent(&app), listings, "the change named the order by its id");
    assert_eq!(executed(&app, Transaction::ModifyStandingOrder), 1);
    assert_eq!(statuses(&app), [tracked(5, TrackedStatus::Accepted)]);
    assert_eq!(the_standing_order(&mut app).payment.amount, eur(78_000));
}

#[test]
fn a_change_the_bank_doesnt_allow_is_refused_before_review() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).fixed_standing_order_schedule());
    let listed = the_standing_order(&mut app);
    let report = app.report.clone().unwrap();
    let rules = report.accounts.iter().find_map(|a| a.services.standing_order_change_rules).unwrap();
    assert!(rules.amount && !rules.execution_day, "the app greys out what can't change");
    let set_up = app.messages();
    let OrderRequest::ChangeStandingOrder { held, mut order, effective } = changed(&listed, 6, listed.payment.amount)
    else {
        unreachable!()
    };
    order.schedule.execution_day = if order.schedule.execution_day == 1 { 2 } else { 1 };

    let refused = app.prepare(&OrderRequest::ChangeStandingOrder { held, order, effective }).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::Unsupported, "{refused:?}");
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
    assert!(app.prepare(&changed(&listed, 7, eur(80_000))).is_ok(), "the amount may change");
}

#[test]
fn a_standing_order_on_a_day_the_bank_doesnt_allow_is_refused_before_review() {
    let mut app = App::new(Scenario::new().standing_order_days(&[1, 15]));
    let set_up = app.messages();
    let mut first = first_day();
    while [1, 15].contains(&first.day()) {
        first = first.add_days(1);
    }

    let refused = app.prepare(&OrderRequest::StandingOrder(new_standing_order(1, first))).unwrap_err();

    assert!(matches!(refused.kind, BankErrorKind::Unsupported | BankErrorKind::InvalidRequest), "{refused:?}");
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
}

#[test]
fn a_dated_change_applies_from_the_day_the_user_chose() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).dated_standing_order_changes(1));
    let listed = the_standing_order(&mut app);
    let services = app.report.clone().unwrap().accounts[0].services;
    assert!(services.standing_order_dated_changes.is_some(), "the app offers a date");
    let from = its_first_execution(&listed);
    let order = changed_from(&listed, 18, eur(80_000), Some(from));

    let prepared = app.prepare(&order).unwrap();
    assert!(
        matches!(prepared.summary.kind, OrderKind::ChangeStandingOrder { effective: Some(day), .. } if day == from)
    );
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(executed(&app, Transaction::ModifyStandingOrder), 1);
}

#[test]
fn a_dated_change_or_deletion_the_bank_doesnt_offer_is_refused_before_review() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let services = app.report.clone().unwrap().accounts[0].services;
    assert_eq!((services.standing_order_dated_changes, services.standing_order_dated_deletions), (None, None));
    let set_up = app.messages();
    let from = Some(its_first_execution(&listed));

    for order in [changed_from(&listed, 19, eur(80_000), from), deletion_from(&listed, 20, from)] {
        let refused = app.prepare(&order).unwrap_err();
        assert_eq!(refused.kind, BankErrorKind::Unsupported, "{refused:?}");
    }
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
}

#[test]
fn a_change_whose_answer_is_lost_is_in_doubt() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let scenario = Scenario::new().standing_order(rent("STO-1"));
    let mut app = App::new(scenario.fault(At::Transaction(Transaction::ModifyStandingOrder), lost));
    let listed = the_standing_order(&mut app);

    let result = app.send(&changed(&listed, 8, eur(80_000)));

    assert_eq!(result.outcome, PaymentOutcome::Unknown);
    assert_eq!(statuses(&app), [tracked(8, TrackedStatus::InDoubt(DoubtReason::NoAnswer))]);
    assert_eq!(app.mock.ledger().submissions(Transaction::ModifyStandingOrder), 1);
}

// -- Suspending and deleting -----------------------------------------------------

#[test]
fn a_deletion_is_prepared_from_the_listed_order_and_needs_no_listing() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let listings = hkcdb_sent(&app);
    let order = deletion(&listed, 9);

    let prepared = app.prepare(&order).unwrap();
    assert_eq!(prepared.summary.kind, OrderKind::DeleteStandingOrder { effective: None });
    assert_eq!((prepared.summary.payee_name.as_str(), prepared.summary.amount), (fixtures::PAYEE, eur(75_000)));
    assert!(!prepared.recipe.is_empty() && prepared.conversions.is_empty());
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(hkcdb_sent(&app), listings);
    assert_eq!(statuses(&app), [tracked(9, TrackedStatus::Accepted)], "the record names the deletion");
    assert!(list_standing_orders(&mut app).unwrap().is_empty(), "the bank no longer holds it");
}

/// Regression: a recipe was held only to the summary it shows, so of two
/// identical standing orders the reviewed one's recipe could act on the
/// other.
#[test]
fn a_recipe_acts_only_on_the_held_order_it_was_prepared_for() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).standing_order(rent("STO-2")));
    let listed = list_standing_orders(&mut app).unwrap();
    let [first, second] = listed.as_slice() else { panic!("{listed:?}") };
    let prepared = app.prepare(&deletion(first, 9)).unwrap();
    assert_eq!(prepared.check_describes(&deletion(second, 9)), Ok(()), "the two look the same");

    let result = app.submit(&deletion(second, 9), &prepared, |script| answers(script, &[fixtures::PIN]));

    assert!(matches!(result.outcome, PaymentOutcome::NotSent(_)), "{:?}", result.outcome);
    assert_eq!(app.mock.ledger().submissions(Transaction::DeleteStandingOrder), 0);
}

#[test]
fn a_bank_that_wants_the_orders_data_gets_the_listed_order() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).order_data_required(true));
    let listed = the_standing_order(&mut app);
    let listings = hkcdb_sent(&app);

    let result = app.send(&deletion(&listed, 10));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(hkcdb_sent(&app), listings, "the reference carries the listed order: no second listing");
    assert_eq!(app.mock.ledger().submissions(Transaction::DeleteStandingOrder), 1);
    assert_eq!(statuses(&app), [tracked(10, TrackedStatus::Accepted)], "one entry, not one per attempt");
}

#[test]
fn a_dated_deletion_applies_from_the_day_the_user_chose() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")).dated_standing_order_deletion(true));
    let listed = the_standing_order(&mut app);
    let services = app.report.clone().unwrap().accounts[0].services;
    assert!(services.standing_order_dated_deletions.is_some(), "the app offers a date");
    let from = its_first_execution(&listed);
    let order = deletion_from(&listed, 21, Some(from));

    let prepared = app.prepare(&order).unwrap();
    assert_eq!(prepared.summary.kind, OrderKind::DeleteStandingOrder { effective: Some(from) });
    let result = app.submit(&order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(statuses(&app), [tracked(21, TrackedStatus::Accepted)]);
}

#[test]
fn a_reference_kontofux_didnt_hand_out_is_refused_before_review() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let mut listed = the_standing_order(&mut app);
    listed.backend_ref = Some("STO-1".into());
    let set_up = app.messages();

    let refused = app.prepare(&deletion(&listed, 11)).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::InvalidRequest, "{refused:?}");
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
}

#[test]
fn deleting_an_order_the_bank_no_longer_holds_executes_nothing() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let first = app.send(&deletion(&listed, 11));
    assert_eq!(first.outcome, PaymentOutcome::Accepted);
    app.settle_all();

    let again = app.send(&deletion(&listed, 22));

    assert!(matches!(again.outcome, PaymentOutcome::Rejected { .. }), "{again:?}");
    assert_eq!(executed(&app, Transaction::DeleteStandingOrder), 1);
    assert!(app.tracked().is_empty());
}

/// What one failure point must leave: the outcome the app is told, and
/// whether the bank executed the order.
type Expected = fn(&PaymentOutcome) -> bool;

/// Runs `transaction`'s order, made by `order` from the bank's one standing
/// order, through every point where it can fail: what the user is told
/// matches what the bank executed, and only an order in doubt stays
/// tracked.
fn every_failure_point(transaction: Transaction, order: fn(&ListedStandingOrder) -> OrderRequest) {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let not_sent = Fault::ConnectionLost(Delivery::NotSent);
    let at = At::Transaction(transaction);
    let network: Expected = |o| matches!(o, PaymentOutcome::NotSent(e) if e.kind == BankErrorKind::Network);
    let unknown: Expected = |o| *o == PaymentOutcome::Unknown;
    let cancelled: Expected = |o| *o == PaymentOutcome::Cancelled;
    let rejected: Expected = |o| matches!(o, PaymentOutcome::Rejected { .. });
    let pin_and_tan: &[&str] = &[fixtures::PIN, fixtures::TAN];
    let cases: Vec<(Scenario, &[&str], Expected, usize)> = vec![
        // Executed, the answer lost.
        (Scenario::new().fault(At::Authorisation, lost), pin_and_tan, unknown, 1),
        // Perhaps arrived, perhaps not.
        (Scenario::new().fault(at, lost), pin_and_tan, unknown, 0),
        (Scenario::new().fault(at, not_sent), pin_and_tan, network, 0),
        (Scenario::new(), &[], cancelled, 0),
        (Scenario::new(), &[fixtures::PIN], cancelled, 0),
        (Scenario::new(), &[fixtures::PIN, "000000"], rejected, 0),
    ];
    for (index, (scenario, secrets, expected, executed_count)) in cases.into_iter().enumerate() {
        let mut app = App::new(scenario.standing_order(rent("STO-1")));
        let listed = the_standing_order(&mut app);
        let order = order(&listed);
        let prepared = app.prepare(&order).unwrap();

        let result = app.submit(&order, &prepared, |script| answers(script, secrets));

        assert!(expected(&result.outcome), "{transaction:?} case {index}: {result:?}");
        assert_eq!(executed(&app, transaction), executed_count, "{transaction:?} case {index}");
        let in_doubt = result.outcome == PaymentOutcome::Unknown;
        assert_eq!(
            app.tracked().len(),
            usize::from(in_doubt),
            "{transaction:?} case {index}: only in doubt is tracked"
        );
    }
}

#[test]
fn every_failure_point_of_a_new_standing_order_says_what_the_bank_holds() {
    every_failure_point(Transaction::CreateStandingOrder, |_| {
        OrderRequest::StandingOrder(new_standing_order(12, first_day()))
    });
}

#[test]
fn every_failure_point_of_a_change_says_what_the_bank_holds() {
    every_failure_point(Transaction::ModifyStandingOrder, |listed| changed(listed, 12, eur(80_000)));
}

#[test]
fn every_failure_point_of_a_deletion_says_what_the_bank_holds() {
    every_failure_point(Transaction::DeleteStandingOrder, |listed| deletion(listed, 12));
}

#[test]
fn a_deletion_the_bank_refuses_deletes_nothing() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1").deletable(Some(false))));
    let listed = the_standing_order(&mut app);
    assert_eq!(listed.delete, Availability::NotOffered, "the app offers no deletion");

    let result = app.send(&deletion(&listed, 13));

    assert!(matches!(result.outcome, PaymentOutcome::Rejected { .. }), "{result:?}");
    assert_eq!(list_standing_orders(&mut app).unwrap().len(), 1);
}

#[test]
fn a_deletion_whose_answer_is_lost_stays_in_doubt_across_restarts() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let scenario = Scenario::new().standing_order(rent("STO-1"));
    let mut app = App::new(scenario.fault(At::Transaction(Transaction::DeleteStandingOrder), lost));
    let listed = the_standing_order(&mut app);

    assert_eq!(app.send(&deletion(&listed, 14)).outcome, PaymentOutcome::Unknown);

    app.crash_before_the_response_was_stored();
    app.prepare(&OrderRequest::StandingOrder(new_standing_order(15, first_day()))).unwrap();
    assert!(matches!(statuses(&app).as_slice(), [(Some(14), TrackedStatus::InDoubt(_))]), "{:?}", statuses(&app));
    assert_eq!(app.mock.ledger().submissions(Transaction::DeleteStandingOrder), 1, "never sent twice");
}

#[test]
fn a_reviewed_deletion_that_isnt_the_stored_one_is_never_sent() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let order = deletion(&listed, 16);
    let prepared = app.prepare(&order).unwrap();
    let unreadable = PreparedOrder { recipe: vec![1], ..prepared.clone() };
    let mut other = listed.clone();
    other.payment.amount = eur(1);
    let set_up = app.messages();

    let result = app.submit(&order, &unreadable, |script| answers(script, &[fixtures::PIN]));
    assert_eq!(not_sent_kind(&result), BankErrorKind::Stale, "review it again");
    let result = app.submit(&deletion(&other, 16), &prepared, |script| answers(script, &[fixtures::PIN]));
    assert_eq!(not_sent_kind(&result), BankErrorKind::InvalidRequest);
    assert_eq!(app.messages(), set_up, "nothing reached the bank");
}

#[test]
fn a_suspension_names_the_listed_order() {
    let mut app = App::new(Scenario::new().standing_order(rent("STO-1")));
    let listed = the_standing_order(&mut app);
    let order = OrderRequest::SuspendStandingOrder {
        order_ref: 17,
        account: account(),
        held: listed.held().unwrap(),
        suspension: StandingOrderSuspension::Executions(2),
    };

    let result = app.send(&order);

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(executed(&app, Transaction::SuspendStandingOrder), 1);
    assert_eq!(statuses(&app), [tracked(17, TrackedStatus::Accepted)]);
    let end = Some(StandingOrderSuspension::Executions(2));
    let listed = ListedSuspension { yearly: false, from: None, end, amount: None };
    assert_eq!(the_standing_order(&mut app).suspension, Some(listed), "the bank lists the suspension");
}

// -- Transfers on a later date ---------------------------------------------------------

fn dated_transfer(order_ref: u64, date: Date, minor: i64) -> PaymentRequest {
    PaymentRequest {
        order_ref,
        account: account(),
        kind: PaymentKind::Scheduled(date),
        payee_name: fixtures::PAYEE.into(),
        payee_iban: fixtures::PAYEE_IBAN.into(),
        payee_bic: None,
        amount: eur(minor),
        purpose: "Rechnung 7".into(),
        end_to_end_reference: format!("KFX-CSE-{order_ref}"),
    }
}

/// A login whose bank holds one transfer for in a week; that transfer as
/// listed.
fn holding_a_dated_transfer(scenario: Scenario) -> (App, ListedTransfer) {
    let mut app = App::new(scenario);
    let result = app.send(&OrderRequest::Transfer(dated_transfer(1, today().add_days(7), 4_200)));
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    app.settle_all();
    let listed = list_scheduled_transfers(&mut app).unwrap();
    let [transfer] = listed.as_slice() else { panic!("{listed:?}") };
    (app, transfer.clone())
}

#[test]
fn a_transfer_on_a_later_date_is_listed_changed_and_deleted() {
    let (mut app, listed) = holding_a_dated_transfer(Scenario::new());
    assert_eq!(listed.execution_date, today().add_days(7));
    assert_eq!((listed.payment.amount, listed.payment.purpose.as_str()), (eur(4_200), "Rechnung 7"));
    assert_eq!(listed.payment.end_to_end_reference.as_deref(), Some("KFX-CSE-1"));

    let later = today().add_days(9);
    let change = OrderRequest::ChangeScheduled { held: listed.held().unwrap(), order: dated_transfer(2, later, 5_000) };
    let prepared = app.prepare(&change).unwrap();
    assert_eq!(prepared.summary.kind, OrderKind::ChangeScheduled(later));
    let result = app.submit(&change, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]));
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(statuses(&app), [tracked(2, TrackedStatus::Accepted)]);
    app.settle_all();
    let [now] = list_scheduled_transfers(&mut app).unwrap().try_into().unwrap();
    assert_eq!((now.execution_date, now.payment.amount), (later, eur(5_000)));

    let delete = OrderRequest::DeleteScheduled { order_ref: 3, account: account(), held: now.held().unwrap() };
    assert_eq!(app.send(&delete).outcome, PaymentOutcome::Accepted);
    assert!(list_scheduled_transfers(&mut app).unwrap().is_empty());
}

#[test]
fn a_dated_transfer_whose_bank_wants_its_data_is_deleted_as_listed() {
    let (mut app, listed) = holding_a_dated_transfer(Scenario::new().order_data_required(true));
    let delete = OrderRequest::DeleteScheduled { order_ref: 4, account: account(), held: listed.held().unwrap() };

    let result = app.send(&delete);

    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(app.mock.ledger().submissions(Transaction::DeleteScheduledTransfer), 1);
    assert!(list_scheduled_transfers(&mut app).unwrap().is_empty());
}

#[test]
fn a_changed_date_outside_the_lead_days_is_refused_before_review() {
    let (mut app, listed) = holding_a_dated_transfer(Scenario::new());
    let set_up = app.messages();
    let change = OrderRequest::ChangeScheduled {
        held: listed.held().unwrap(),
        order: dated_transfer(5, today().add_days(400), 4_200),
    };

    let refused = app.prepare(&change).unwrap_err();

    assert!(matches!(refused.problem, Some(RequestProblem::ExecutionDateNotAllowed { .. })), "{refused:?}");
    assert_eq!(app.messages(), set_up);
}
