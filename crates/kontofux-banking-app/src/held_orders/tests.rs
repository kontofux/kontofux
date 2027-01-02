/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_banking::{BankError, BankErrorKind, HeldListing};
use kontofux_core::{
    AccountType, BackendId, BankAccount, BankExtras, ConnectionKind, Currency, FinTsPinTan, HeldList, HeldPayment,
    LinkDecision, ListedStandingOrder, ListedTransfer, Money, StandingOrderPeriod, StandingOrderSchedule,
};

use super::*;

const TODAY: Date = Date::new(2026, 5, 20).unwrap();
const AT: Timestamp = Timestamp(1_780_000_000);

/// The id of the only connection.
const FIRST: u64 = 1;

/// A linked account, and the plan for both of its lists.
fn planned_account() -> (Database, PlannedHeldOrders) {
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
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("1".into()));
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    let remote = BankAccount { backend_ref: Some("11".into()), ..BankAccount::default() };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
    assert_eq!(connection, FIRST);
    let operations = SupportedOperations { standing_orders: true, dated_transfers: true, ..Default::default() };
    let (connection, link) = (db.bank_connection(connection).unwrap(), db.account_link(account).unwrap());
    let plan = planned(&db, connection, link, TODAY, operations).unwrap();
    assert!(plan.fetch.standing_orders && plan.fetch.scheduled_transfers);
    (db, plan)
}

fn payment(payee: &str) -> HeldPayment {
    HeldPayment {
        payee_name: payee.into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(75_000, Currency::EUR),
        purpose: "Miete".into(),
        end_to_end_reference: None,
    }
}

fn standing_order(payee: &str) -> ListedStandingOrder {
    ListedStandingOrder {
        payment: payment(payee),
        schedule: StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 3,
            first_execution: None,
            last_execution: None,
        },
        suspension: None,
        change: Availability::Offered,
        suspend: Availability::NotOffered,
        delete: Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    }
}

fn transfer(payee: &str) -> ListedTransfer {
    ListedTransfer {
        payment: payment(payee),
        execution_date: TODAY.add_days(7),
        change: Availability::Offered,
        delete: Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    }
}

fn result(
    plan: &PlannedHeldOrders,
    standing_orders: SyncHeldOrders<ListedStandingOrder>,
    scheduled_transfers: SyncHeldOrders<ListedTransfer>,
) -> AccountHeldOrders {
    AccountHeldOrders {
        account: plan.fetch.account.clone(),
        standing_orders: Some(standing_orders),
        scheduled_transfers: Some(scheduled_transfers),
    }
}

fn read<T>(orders: Vec<T>) -> SyncHeldOrders<T> {
    SyncHeldOrders::Read(HeldListing::all(orders))
}

fn payees(db: &Database, account: u64) -> (Option<Vec<&str>>, Option<Vec<&str>>) {
    let standing_orders = match db.held_standing_orders(account) {
        HeldList::NeverRead => None,
        HeldList::Read { orders, .. } => Some(orders.iter().map(|order| order.payment.payee_name.as_str()).collect()),
    };
    let transfers = match db.held_scheduled_transfers(account) {
        HeldList::NeverRead => None,
        HeldList::Read { orders, .. } => Some(orders.iter().map(|order| order.payment.payee_name.as_str()).collect()),
    };
    (standing_orders, transfers)
}

fn attempt(db: &Database, account: u64, kind: HeldKind) -> Option<HeldAttempt> {
    db.held_orders_attempt(account, kind).0
}

#[test]
fn each_list_read_is_kept_as_its_kind() {
    let (mut db, plan) = planned_account();
    let account = plan.account_id;
    let results = vec![result(&plan, read(vec![standing_order("Landlord")]), read(vec![transfer("Garage")]))];

    assert_eq!(apply(&mut db, FIRST, &[plan], results, TODAY, AT).failed, []);

    assert_eq!(payees(&db, account), (Some(vec!["Landlord"]), Some(vec!["Garage"])));
    for kind in [HeldKind::StandingOrders, HeldKind::ScheduledTransfers] {
        assert_eq!(attempt(&db, account, kind), Some(HeldAttempt { day: TODAY, outcome: HeldOutcome::Done }));
    }
    let HeldList::Read { at, complete, outdated, .. } = db.held_standing_orders(account) else { panic!("kept") };
    assert_eq!((at, complete, outdated), (AT, true, false));
}

fn plan_on(db: &Database, account: u64, day: Date) -> Option<PlannedHeldOrders> {
    let operations = SupportedOperations { standing_orders: true, dated_transfers: true, ..Default::default() };
    planned(db, db.bank_connection(FIRST).unwrap(), db.account_link(account).unwrap(), day, operations)
}

/// Only the user's choice lets a sync ask for a TAN, and "by hand" keeps the
/// lists out of it.
#[test]
fn the_user_s_choice_decides_what_a_sync_asks_for() {
    let (mut db, plan) = planned_account();
    let account = plan.account_id;
    assert!(!plan.fetch.ask_for_tan, "nobody chose");
    // Also if the bank turned out to want one.
    let needs_tan = HeldAttempt { day: TODAY, outcome: HeldOutcome::NeedsTan };
    db.record_held_attempt(account, FIRST, HeldKind::StandingOrders, needs_tan);
    assert_eq!(plan_on(&db, account, TODAY), Some(plan.clone()));

    db.set_held_fetching(account, HeldFetching::Always);
    let asks = HeldOrdersFetch { ask_for_tan: true, ..plan.fetch.clone() };
    assert_eq!(plan_on(&db, account, TODAY).map(|plan| plan.fetch), Some(asks));
    db.set_held_fetching(account, HeldFetching::ByHand);
    assert_eq!(plan_on(&db, account, TODAY), None);
}

/// A skipped TAN is asked for again on the next day and is no failure. Nor is
/// what the bank refuses after it in the same dialog: the lists read before
/// keep their own results, whatever place they have in the plan.
#[test]
fn a_skipped_tan_pauses_nothing() {
    let (mut db, first) = planned_account();
    let second = db.add_account("Bank", "Joint".into(), AccountType::Checking, Money::zero(Currency::EUR));
    let remote = BankAccount { backend_ref: Some("12".into()), ..BankAccount::default() };
    db.link_bank_accounts(FIRST, &[(remote, LinkDecision::Link(second))]).unwrap();
    let account = first.account_id;
    db.set_held_fetching(account, HeldFetching::Always);
    let plans = [account, second].map(|account| plan_on(&db, account, TODAY).unwrap());
    fn refused<T>() -> SyncHeldOrders<T> {
        SyncHeldOrders::Failed(BankError::new(BankErrorKind::Rejected, "x"))
    }
    let results =
        vec![result(&plans[0], SyncHeldOrders::Skipped, refused()), result(&plans[1], refused(), read(vec![]))];

    let not_brought = apply(&mut db, FIRST, &plans, results, TODAY, AT);

    assert_eq!(not_brought, NotBrought { failed: vec![second], skipped: vec![account], tan_refused: None });
    for kind in [HeldKind::StandingOrders, HeldKind::ScheduledTransfers] {
        let declined = HeldAttempt { day: TODAY, outcome: HeldOutcome::Declined };
        assert_eq!(db.held_orders_attempt(account, kind), (Some(declined), 0), "{kind:?}");
    }
    let failed = HeldAttempt { day: TODAY, outcome: HeldOutcome::Failed };
    assert_eq!(attempt(&db, second, HeldKind::StandingOrders), Some(failed), "read before the skip");
    assert_eq!(plan_on(&db, account, TODAY), None, "not again on this day");
    assert_eq!(plan_on(&db, account, TODAY.add_days(1)), Some(plans[0].clone()));
}

/// Not every bank announces that it wants a TAN for a list.
#[test]
fn a_sync_learns_whether_a_list_needs_a_tan() {
    let (mut db, plan) = planned_account();
    let account = plan.account_id;
    let needs = |db: &Database| db.held_orders_need_tan(account, HeldKind::StandingOrders);
    let asking =
        PlannedHeldOrders { fetch: HeldOrdersFetch { ask_for_tan: true, ..plan.fetch.clone() }, ..plan.clone() };
    let mut became = |plan: &PlannedHeldOrders, list| {
        let results = vec![result(plan, list, read(vec![]))];
        apply(&mut db, FIRST, std::slice::from_ref(plan), results, TODAY, AT);
        needs(&db)
    };
    let refused = || SyncHeldOrders::Ended(BankError::new(BankErrorKind::TanRefused, "x"));
    let lost = SyncHeldOrders::Ended(BankError::new(BankErrorKind::Network, "x"));
    assert!(!became(&asking, lost));
    for asks in [refused(), SyncHeldOrders::Skipped] {
        assert!(became(&asking, asks.clone()), "{asks:?}");
        assert!(became(&asking, read(vec![])), "perhaps after a TAN");
        assert!(!became(&plan, read(vec![])), "without one");
    }
    assert!(became(&plan, SyncHeldOrders::NeedsTan));
}

/// Whatever keeps a list from being read, the one kept stays, and the
/// attempt decides when a sync asks again.
#[test]
fn a_list_not_read_leaves_the_kept_one_and_notes_why() {
    let error = || SyncHeldOrders::Failed(BankError::new(BankErrorKind::Rejected, "x"));
    let cases = [
        (SyncHeldOrders::NotOffered, HeldOutcome::NotOffered, false),
        (SyncHeldOrders::NeedsTan, HeldOutcome::NeedsTan, false),
        (error(), HeldOutcome::Failed, true),
        // As if it hadn't been asked for.
        (SyncHeldOrders::NotTried, HeldOutcome::Done, false),
    ];
    for (list, outcome, fails) in cases {
        let (mut db, plan) = planned_account();
        let account = plan.account_id;
        let plans = [plan.clone()];
        let first = vec![result(&plan, read(vec![standing_order("Landlord")]), read(vec![transfer("Garage")]))];
        apply(&mut db, FIRST, &plans, first, TODAY, AT);

        let next = TODAY.add_days(1);
        let results = vec![result(&plan, list.clone(), read(vec![]))];
        let failed = apply(&mut db, FIRST, &plans, results, next, AT).failed;

        assert_eq!(failed, if fails { vec![account] } else { vec![] }, "{list:?}");
        assert_eq!(payees(&db, account), (Some(vec!["Landlord"]), Some(vec![])), "{list:?}");
        let day = if outcome == HeldOutcome::Done { TODAY } else { next };
        assert_eq!(attempt(&db, account, HeldKind::StandingOrders), Some(HeldAttempt { day, outcome }), "{list:?}");
    }
}

#[test]
fn either_list_failing_makes_the_account_one_that_failed() {
    fn refused<T>() -> SyncHeldOrders<T> {
        SyncHeldOrders::Failed(BankError::new(BankErrorKind::Rejected, "x"))
    }
    let (mut db, plan) = planned_account();
    let plans = [plan.clone()];
    for (standing, scheduled, fails) in
        [(refused(), read(vec![]), true), (read(vec![]), refused(), true), (read(vec![]), read(vec![]), false)]
    {
        let results = vec![result(&plan, standing, scheduled)];
        assert_eq!(apply(&mut db, FIRST, &plans, results, TODAY, AT).failed.len(), usize::from(fails));
    }
}

/// A list cut short counts as failed only where the complete one stays.
#[test]
fn a_list_cut_short_never_replaces_a_complete_one() {
    let (mut db, plan) = planned_account();
    let account = plan.account_id;
    let plans = [plan.clone()];
    let cut = |payee: &str| {
        let listing = HeldListing { orders: vec![standing_order(payee)], cut_short: true, left_out: 0 };
        vec![result(&plan, SyncHeldOrders::Read(listing), read(vec![]))]
    };
    assert_eq!(apply(&mut db, FIRST, &plans, cut("Landlord"), TODAY, AT).failed, []);
    assert_eq!(payees(&db, account).0, Some(vec!["Landlord"]), "better than nothing");
    apply(&mut db, FIRST, &plans, vec![result(&plan, read(vec![standing_order("Gym")]), read(vec![]))], TODAY, AT);

    assert_eq!(apply(&mut db, FIRST, &plans, cut("Landlord"), TODAY, AT).failed, [account]);

    let HeldList::Read { orders, complete, outdated, .. } = db.held_standing_orders(account) else { panic!("kept") };
    assert_eq!((orders[0].payment.payee_name.as_str(), complete, outdated), ("Gym", true, true));
}

#[test]
fn orders_left_out_are_counted() {
    let (mut db, plan) = planned_account();
    let listing = HeldListing { orders: vec![standing_order("Landlord")], cut_short: false, left_out: 3 };
    let results = vec![result(&plan, SyncHeldOrders::Read(listing), read(vec![]))];
    assert_eq!(apply(&mut db, FIRST, std::slice::from_ref(&plan), results, TODAY, AT).failed, []);
    assert_eq!(db.held_orders_left_out(plan.account_id, HeldKind::StandingOrders), 3);
    assert!(matches!(db.held_standing_orders(plan.account_id), HeldList::Read { complete: false, .. }));
}

/// A result for another account, or one with a list too few, changes
/// nothing.
#[test]
fn results_that_dont_answer_the_plan_are_not_kept() {
    let (mut db, plan) = planned_account();
    let answer = result(&plan, read(vec![]), read(vec![]));
    let mut other = answer.clone();
    other.account.backend_ref = Some("12".into());
    let less = AccountHeldOrders { scheduled_transfers: None, ..answer };
    for wrong in [other, less] {
        assert_eq!(apply(&mut db, FIRST, std::slice::from_ref(&plan), vec![wrong], TODAY, AT).failed, []);
        assert_eq!(payees(&db, plan.account_id), (None, None));
    }
}

/// The helper may have died over a list: the next sync of the day goes
/// without those planned, and only those.
#[test]
fn a_breakdown_counts_against_the_lists_planned() {
    let (mut db, plan) = planned_account();
    record_breakdown(&mut db, FIRST, std::slice::from_ref(&plan), TODAY);
    for kind in [HeldKind::StandingOrders, HeldKind::ScheduledTransfers] {
        assert!(!db.asks_for_held_orders(plan.account_id, kind, TODAY), "{kind:?}");
    }

    let (mut db, mut plan) = planned_account();
    let account = plan.account_id;
    plan.fetch.scheduled_transfers = false;
    record_breakdown(&mut db, FIRST, &[plan], TODAY);
    assert!(!db.asks_for_held_orders(account, HeldKind::StandingOrders, TODAY));
    assert!(db.asks_for_held_orders(account, HeldKind::StandingOrders, TODAY.add_days(1)));
    assert!(db.asks_for_held_orders(account, HeldKind::ScheduledTransfers, TODAY));
}

/// The account went to another connection while the lists were read.
#[test]
fn lists_of_a_connection_the_account_left_are_not_kept() {
    let (mut db, plan) = planned_account();
    let account = plan.account_id;
    let plans = [plan.clone()];
    let results = |list| vec![result(&plan, list, read(vec![transfer("Garage")]))];
    let other = FIRST + 1;
    assert_eq!(apply(&mut db, other, &plans, results(SyncHeldOrders::NeedsTan), TODAY, AT).failed, []);
    record_breakdown(&mut db, other, &plans, TODAY);
    assert_eq!(payees(&db, account), (None, None));
    for kind in [HeldKind::StandingOrders, HeldKind::ScheduledTransfers] {
        assert_eq!(attempt(&db, account, kind), None);
        assert!(db.asks_for_held_orders(account, kind, TODAY));
    }
}

/// Two accounts of one connection whose lists a sync asks for.
fn two_accounts() -> (Database, [u64; 2]) {
    let (mut db, first) = planned_account();
    let second = db.add_account("Bank", "Joint".into(), AccountType::Checking, Money::zero(Currency::EUR));
    let remote = |backend_ref: &str| BankAccount { backend_ref: Some(backend_ref.into()), ..BankAccount::default() };
    let accounts = [first.account_id, second];
    let links = [(remote("11"), accounts[0]), (remote("12"), accounts[1])];
    let links = links.map(|(remote, account)| (remote, LinkDecision::Link(account)));
    db.link_bank_accounts(FIRST, &links).unwrap();
    (db, accounts)
}

/// Gives the lists of `plans` their `answers`, one after the other, until one
/// ends the dialog or the answers run out: the rest isn't tried. Whether one
/// ended it.
fn answer_in_turn(
    db: &mut Database,
    plans: &[PlannedHeldOrders],
    answers: impl IntoIterator<Item = SyncHeldOrders<()>>,
    day: Date,
) -> (NotBrought, bool) {
    fn of<T>(answer: SyncHeldOrders<()>) -> SyncHeldOrders<T> {
        match answer {
            SyncHeldOrders::Read(_) => read(Vec::new()),
            SyncHeldOrders::Skipped => SyncHeldOrders::Skipped,
            SyncHeldOrders::Failed(error) => SyncHeldOrders::Failed(error),
            SyncHeldOrders::Ended(error) => SyncHeldOrders::Ended(error),
            other => panic!("{other:?}"),
        }
    }
    let (mut answers, mut ended) = (answers.into_iter(), false);
    let mut next = || match answers.next().filter(|_| !ended) {
        Some(answer) => {
            ended = matches!(answer, SyncHeldOrders::Ended(_));
            Some(answer)
        }
        None => None,
    };
    let results = plans
        .iter()
        .map(|plan| AccountHeldOrders {
            account: plan.fetch.account.clone(),
            standing_orders: plan.fetch.standing_orders.then(|| next().map_or(SyncHeldOrders::NotTried, of)),
            scheduled_transfers: plan.fetch.scheduled_transfers.then(|| next().map_or(SyncHeldOrders::NotTried, of)),
        })
        .collect();
    (apply(db, FIRST, plans, results, day, AT), ended)
}

fn plans_on(db: &Database, accounts: &[u64], day: Date) -> Vec<PlannedHeldOrders> {
    accounts.iter().filter_map(|account| plan_on(db, *account, day)).collect()
}

fn ended(kind: BankErrorKind) -> SyncHeldOrders<()> {
    SyncHeldOrders::Ended(BankError::new(kind, "x"))
}

/// A bank that ends the dialog over a list leaves everything after it
/// untried, also the statements. That costs them three days, then one sync a
/// week, however many lists and accounts there are.
#[test]
fn lists_that_end_the_dialog_pause_together_and_soon_let_the_statements_through() {
    let (mut db, accounts) = two_accounts();
    let days = (0..20).filter(|offset| {
        let day = TODAY.add_days(*offset);
        let plans = plans_on(&db, &accounts, day);
        if plans.is_empty() {
            return false;
        }
        // The first list asked for ends the dialog.
        let (not_brought, ended) = answer_in_turn(&mut db, &plans, [ended(BankErrorKind::Network)], day);
        assert_eq!((not_brought.failed, not_brought.tan_refused), (accounts.to_vec(), None));
        ended
    });
    assert_eq!(days.collect::<Vec<_>>(), [0, 1, 2, 9, 16], "the days without statements");
}

/// Skipping the TAN for one list doesn't hide that a later one ends the dialog
/// or that its TAN was refused: that one is paused too, so that what comes after
/// has its turn.
#[test]
fn a_skip_hides_no_list_that_ends_the_rest() {
    for kind in [BankErrorKind::TanRefused, BankErrorKind::Network, BankErrorKind::Rejected] {
        let (mut db, accounts) = two_accounts();
        for account in accounts {
            db.set_held_fetching(account, HeldFetching::Always);
        }
        let days = (0..5).filter(|offset| {
            let day = TODAY.add_days(*offset);
            let plans = plans_on(&db, &accounts, day);
            let (not_brought, ended) = answer_in_turn(&mut db, &plans, [SyncHeldOrders::Skipped, ended(kind)], day);
            if *offset == 0 {
                assert_eq!((&not_brought.failed[..], &not_brought.skipped[..]), (&accounts[..], &accounts[..1]));
                let refused = (kind == BankErrorKind::TanRefused).then_some(accounts[0]);
                assert_eq!(not_brought.tan_refused, refused);
            }
            ended
        });
        assert_eq!(days.collect::<Vec<_>>(), [0, 1, 2], "the days without statements, {kind:?}");
    }
}

/// Only a refusal may come of the skipped TAN that is still open. An answer
/// nobody can read is the bank's own.
#[test]
fn a_skip_hides_no_unreadable_list() {
    for (kind, outcome) in
        [(BankErrorKind::Rejected, HeldOutcome::Declined), (BankErrorKind::Backend, HeldOutcome::Failed)]
    {
        let (mut db, accounts) = two_accounts();
        db.set_held_fetching(accounts[0], HeldFetching::Always);
        let plans = plans_on(&db, &accounts[..1], TODAY);
        let unread = SyncHeldOrders::Failed(BankError::new(kind, "x"));
        answer_in_turn(&mut db, &plans, [SyncHeldOrders::Skipped, unread], TODAY);
        let became = attempt(&db, accounts[0], HeldKind::ScheduledTransfers);
        assert_eq!(became, Some(HeldAttempt { day: TODAY, outcome }), "{kind:?}");
        let wants = [HeldKind::StandingOrders, HeldKind::ScheduledTransfers]
            .map(|kind| db.held_orders_need_tan(accounts[0], kind));
        assert_eq!(wants, [true, false], "the bank wanted a TAN for the skipped one only");
    }
}

/// A list the bank refused is its own failure: it doesn't make those the user
/// cancelled after it fail.
#[test]
fn a_cancel_after_a_refused_list_is_no_failure_of_the_others() {
    let (mut db, accounts) = two_accounts();
    let plans = plans_on(&db, &accounts, TODAY);
    let refused = SyncHeldOrders::Failed(BankError::new(BankErrorKind::Rejected, "x"));

    let (not_brought, _) = answer_in_turn(&mut db, &plans, [refused], TODAY);

    assert_eq!(not_brought.failed, [accounts[0]]);
    assert_eq!(attempt(&db, accounts[0], HeldKind::ScheduledTransfers), None);
    assert_eq!(attempt(&db, accounts[1], HeldKind::StandingOrders), None);
}

/// Before any list failed, what wasn't tried is no failure: something else
/// ended the dialog.
#[test]
fn lists_that_never_had_their_turn_are_asked_for_again() {
    let (mut db, plan) = planned_account();
    let results = vec![result(&plan, SyncHeldOrders::NotTried, SyncHeldOrders::NotTried)];
    assert_eq!(apply(&mut db, FIRST, std::slice::from_ref(&plan), results, TODAY, AT).failed, []);
    assert_eq!(attempt(&db, plan.account_id, HeldKind::StandingOrders), None);
}
