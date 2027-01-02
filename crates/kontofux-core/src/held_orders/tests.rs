/* held_orders/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::extras::{keys, Scope};
use crate::{
    AccountType, Availability, BackendId, BankAccount, BankExtras, ConnectionKind, Currency, FinTsPinTan, HeldPayment,
    HeldStandingOrder, HeldTransfer, LinkDecision, ListedSuspension, Money, PaymentDraft, PaymentOrder,
    PaymentOrderEvent, PaymentOrderKind, PaymentOrderState, PaymentOutcome, PaymentRules, StandingOrderPeriod,
    StandingOrderSchedule, StandingOrderSuspension,
};

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn payment() -> HeldPayment {
    HeldPayment {
        payee_name: "Erika Mustermann".to_string(),
        payee_iban: "DE00500000000098760002".to_string(),
        payee_bic: Some("DEMODEFFXXX".to_string()),
        amount: eur(2_500),
        purpose: "Unterhalt".to_string(),
        end_to_end_reference: Some("KFX-E2E-2".to_string()),
    }
}

fn standing_order(suspension: Option<ListedSuspension>) -> ListedStandingOrder {
    ListedStandingOrder {
        payment: payment(),
        schedule: StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 15,
            first_execution: Some(day(15)),
            last_execution: None,
        },
        suspension,
        change: Availability::Offered,
        suspend: Availability::NotOffered,
        delete: Availability::BankDecides,
        backend_ref: Some("STO-1".to_string()),
        extras: BankExtras::default(),
    }
}

fn transfer() -> ListedTransfer {
    ListedTransfer {
        payment: payment(),
        execution_date: day(20),
        change: Availability::NotOffered,
        delete: Availability::Offered,
        backend_ref: Some("CSE-1".to_string()),
        extras: BankExtras::default(),
    }
}

/// Lists in every form the format has, for the format guard
/// (`schema::tests::sample_database`): also with what this version never
/// stores (a backend's reference).
pub(crate) fn every_form() -> Vec<HeldOrders> {
    let suspensions = [
        None,
        Some(ListedSuspension {
            yearly: false,
            from: None,
            end: Some(StandingOrderSuspension::Executions(2)),
            amount: None,
        }),
        Some(ListedSuspension {
            yearly: true,
            from: Some(day(1)),
            end: Some(StandingOrderSuspension::Until(day(28))),
            amount: Some(eur(1_000)),
        }),
        Some(ListedSuspension { yearly: false, from: Some(day(2)), end: None, amount: None }),
    ];
    let mut standing_orders: Vec<ListedStandingOrder> = suspensions.into_iter().map(standing_order).collect();
    let mut extras = BankExtras::builder();
    extras.text(keys::ORDER_ID, "ORDER-1");
    standing_orders[0].extras = extras.build();
    standing_orders[1].backend_ref = None;
    let attempt = |outcome| Some(HeldAttempt { day: day(29), outcome });
    let only_tried = |account_id, kind, outcome| HeldOrders {
        last_attempt: attempt(outcome),
        ..HeldOrders::unread(account_id, 1, kind)
    };
    vec![
        HeldOrders {
            account_id: 1,
            connection_id: 1,
            items: HeldItems::StandingOrders(standing_orders),
            fetched_at: Some(Timestamp(1_780_000_000)),
            complete: false,
            left_out: 2,
            outdated: false,
            last_attempt: attempt(HeldOutcome::Done),
            failed_days: 0,
        },
        HeldOrders {
            account_id: 1,
            connection_id: 1,
            items: HeldItems::ScheduledTransfers(vec![transfer()]),
            fetched_at: Some(Timestamp(1_770_000_000)),
            complete: true,
            left_out: 0,
            outdated: true,
            last_attempt: attempt(HeldOutcome::Failed),
            failed_days: 2,
        },
        only_tried(2, HeldKind::StandingOrders, HeldOutcome::NeedsTan),
        only_tried(2, HeldKind::ScheduledTransfers, HeldOutcome::Declined),
        only_tried(3, HeldKind::StandingOrders, HeldOutcome::NotOffered),
    ]
}

fn remote(iban: &str) -> BankAccount {
    BankAccount { iban: Some(iban.to_string()), currency: Some(Currency::EUR), ..BankAccount::default() }
}

const GIRO: &str = "DE02120300000000202051";
const SECOND: &str = "DE02500105170137075030";

/// Two connections; the first one's accounts `giro` and `second` have both
/// lists.
struct Setup {
    db: Database,
    first: u64,
    other: u64,
    giro: u64,
    second: u64,
}

/// The id of [`Setup::first`].
const FIRST: u64 = 1;

/// `items`, read through the first connection without a TAN.
fn read(items: HeldItems) -> ReadHeldOrders {
    ReadHeldOrders {
        connection_id: FIRST,
        items,
        at: Timestamp(1_780_000_000),
        day: day(29),
        cut_short: false,
        left_out: 0,
    }
}

fn setup() -> Setup {
    let mut db = Database::empty();
    let mut connection = |name: &str| {
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "10000000".to_string(),
            bic: None,
            server_url: "https://fints.example.invalid/".to_string(),
            user_id: name.to_string(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        db.add_bank_connection(name.to_string(), kind, BackendId::new("test").unwrap(), Some(name.to_string()))
    };
    let (first, other) = (connection("first"), connection("other"));
    assert_eq!(first, FIRST);
    let zero = Money::zero(Currency::EUR);
    let giro = db.add_account("Bank", "Giro".to_string(), AccountType::Checking, zero);
    let second = db.add_account("Bank", "Second".to_string(), AccountType::Checking, zero);
    let decisions = [(remote(GIRO), LinkDecision::Link(giro)), (remote(SECOND), LinkDecision::Link(second))];
    db.link_bank_accounts(first, &decisions).unwrap();
    for account in [giro, second] {
        for items in
            [HeldItems::StandingOrders(vec![standing_order(None)]), HeldItems::ScheduledTransfers(vec![transfer()])]
        {
            assert_eq!(db.store_held_orders(account, read(items)), HeldStored::Stored);
        }
        let link = db.account_links.iter_mut().find(|link| link.account_id == account).unwrap();
        let mut extras = BankExtras::builder();
        extras.text(keys::PRODUCT_NAME, "Giro");
        link.extras = extras.build();
    }
    assert!(db.consistency_report().is_clean());
    Setup { db, first, other, giro, second }
}

/// The accounts with lists, each as often as it has one.
fn listed(db: &Database) -> Vec<u64> {
    db.held_orders.iter().map(|held| held.account_id).collect()
}

#[test]
fn a_list_never_read_is_not_an_empty_one() {
    let Setup { mut db, giro, .. } = setup();
    db.held_orders.clear();
    assert_eq!(db.held_standing_orders(giro), HeldList::NeverRead);
    assert!(!db.held_standing_orders(giro).is_known_empty());

    db.record_held_attempt(
        giro,
        FIRST,
        HeldKind::StandingOrders,
        HeldAttempt { day: day(29), outcome: HeldOutcome::NeedsTan },
    );
    assert_eq!(db.held_standing_orders(giro), HeldList::NeverRead, "only an attempt");
    db.outdate_held_orders(giro, HeldKind::StandingOrders);
    assert_eq!(db.held_standing_orders(giro), HeldList::NeverRead);

    db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    assert!(db.held_standing_orders(giro).is_known_empty());
    assert_eq!(db.held_scheduled_transfers(giro), HeldList::NeverRead, "the other list");
}

#[test]
fn an_empty_list_that_may_lack_orders_is_not_known_empty() {
    let Setup { mut db, giro, .. } = setup();
    let empty = || read(HeldItems::ScheduledTransfers(vec![]));
    db.held_orders.clear();
    db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    db.store_held_orders(giro, ReadHeldOrders { cut_short: true, ..empty() });
    assert!(!db.held_scheduled_transfers(giro).is_known_empty(), "the bank may hold more");

    db.store_held_orders(giro, ReadHeldOrders { left_out: 1, ..empty() });
    assert!(!db.held_scheduled_transfers(giro).is_known_empty(), "one was unreadable");
    assert_eq!(db.held_orders_left_out(giro, HeldKind::ScheduledTransfers), 1);

    db.store_held_orders(giro, empty());
    assert!(db.held_scheduled_transfers(giro).is_known_empty());
    db.outdate_held_orders(giro, HeldKind::ScheduledTransfers);
    assert!(!db.held_scheduled_transfers(giro).is_known_empty(), "an order was sent since");
    let HeldList::Read { outdated: false, .. } = db.held_standing_orders(giro) else { panic!("the other list") };
}

#[test]
fn a_stored_list_is_cut_and_has_no_backend_references() {
    let Setup { mut db, giro, .. } = setup();
    let orders = vec![standing_order(None); MAX_HELD_ORDERS + 3];
    db.store_held_orders(giro, ReadHeldOrders { left_out: 2, ..read(HeldItems::StandingOrders(orders)) });

    let HeldList::Read { orders, complete, .. } = db.held_standing_orders(giro) else { panic!("read") };
    assert_eq!(orders.len(), MAX_HELD_ORDERS);
    assert!(!complete);
    assert!(orders.iter().all(|order| order.backend_ref.is_none()));
    assert_eq!(db.held_orders_left_out(giro, HeldKind::StandingOrders), 5);

    db.store_held_orders(giro, read(HeldItems::ScheduledTransfers(vec![transfer(); MAX_HELD_ORDERS])));
    let HeldList::Read { orders, complete, .. } = db.held_scheduled_transfers(giro) else { panic!("read") };
    assert_eq!((orders.len(), complete), (MAX_HELD_ORDERS, true));
    assert!(orders.iter().all(|transfer| transfer.backend_ref.is_none()));
}

#[test]
fn each_account_has_one_list_of_a_kind_in_order() {
    let Setup { mut db, giro, second, .. } = setup();
    db.held_orders.clear();
    for account in [second, giro, second] {
        db.store_held_orders(account, read(HeldItems::ScheduledTransfers(vec![])));
        db.store_held_orders(account, read(HeldItems::StandingOrders(vec![])));
    }
    let keys: Vec<_> = db.held_orders.iter().map(HeldOrders::key).collect();
    assert_eq!(
        keys,
        [
            (giro, HeldKind::StandingOrders),
            (giro, HeldKind::ScheduledTransfers),
            (second, HeldKind::StandingOrders),
            (second, HeldKind::ScheduledTransfers)
        ]
    );
}

#[test]
fn failed_attempts_count_once_a_day_and_keep_the_list() {
    let Setup { mut db, giro, .. } = setup();
    let kind = HeldKind::StandingOrders;
    let mut attempt = |on, outcome| {
        db.record_held_attempt(giro, FIRST, kind, HeldAttempt { day: day(on), outcome });
        let HeldList::Read { orders: [_], outdated: false, .. } = db.held_standing_orders(giro) else {
            panic!("the list stays");
        };
        db.held_orders_attempt(giro, kind).1
    };
    assert_eq!(attempt(10, HeldOutcome::Failed), 1);
    assert_eq!(attempt(10, HeldOutcome::Failed), 1, "the same day");
    assert_eq!(attempt(11, HeldOutcome::Failed), 2);
    assert_eq!(attempt(12, HeldOutcome::NeedsTan), 2, "no failure");
    assert_eq!(attempt(12, HeldOutcome::Declined), 2);
    assert_eq!(attempt(12, HeldOutcome::NotOffered), 2);
    assert_eq!(attempt(13, HeldOutcome::Done), 0);
}

/// Orders left out don't stop the bank's current list from counting: one
/// odd order would otherwise freeze the list for good.
#[test]
fn a_list_with_orders_left_out_replaces_a_complete_one() {
    let Setup { mut db, giro, .. } = setup();
    let orders = vec![standing_order(None); 2];
    let stored = db.store_held_orders(giro, ReadHeldOrders { left_out: 1, ..read(HeldItems::StandingOrders(orders)) });
    assert_eq!(stored, HeldStored::Stored);
    let HeldList::Read { orders: [_, _], complete: false, outdated: false, .. } = db.held_standing_orders(giro) else {
        panic!("the new list")
    };
    assert_eq!(db.held_orders_left_out(giro, HeldKind::StandingOrders), 1);
}

/// But one of which no order could be read says nothing about them.
#[test]
fn a_list_with_every_order_left_out_never_replaces_a_complete_one() {
    let Setup { mut db, giro, .. } = setup();
    let unread = || ReadHeldOrders { left_out: 1, ..read(HeldItems::StandingOrders(vec![])) };
    assert_eq!(db.store_held_orders(giro, unread()), HeldStored::LastKept);
    let HeldList::Read { orders: [_], complete: true, outdated: true, .. } = db.held_standing_orders(giro) else {
        panic!("the last list stays")
    };
    let failed = HeldAttempt { day: day(29), outcome: HeldOutcome::Failed };
    assert_eq!(db.held_orders_attempt(giro, HeldKind::StandingOrders), (Some(failed), 1));

    // Where there is no such list, it is kept as what it is: not complete.
    db.held_orders.clear();
    assert_eq!(db.store_held_orders(giro, unread()), HeldStored::Stored);
    assert!(matches!(db.held_standing_orders(giro), HeldList::Read { orders: [], complete: false, .. }));
    assert_eq!(db.held_orders_left_out(giro, HeldKind::StandingOrders), 1);
}

/// The last order of an account goes with the list that says there are none,
/// and no sync takes that for a failure.
#[test]
fn a_complete_list_of_none_empties_the_last_one() {
    let Setup { mut db, giro, .. } = setup();
    let HeldList::Read { orders: [_], complete: true, .. } = db.held_standing_orders(giro) else { panic!("one order") };
    let stored = db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    assert_eq!(stored, HeldStored::Stored);
    let HeldList::Read { orders: [], complete: true, outdated: false, .. } = db.held_standing_orders(giro) else {
        panic!("none is left")
    };
    let (attempt, failed_days) = db.held_orders_attempt(giro, HeldKind::StandingOrders);
    assert_eq!((attempt.map(|attempt| attempt.outcome), failed_days), (Some(HeldOutcome::Done), 0));
}

/// The bank still executes the orders a list cut short doesn't name: they
/// must not seem to be gone.
#[test]
fn a_list_cut_short_never_replaces_a_complete_one() {
    let Setup { mut db, giro, .. } = setup();
    let cut = |count, seconds| ReadHeldOrders {
        cut_short: true,
        at: Timestamp(seconds),
        ..read(HeldItems::StandingOrders(vec![standing_order(None); count]))
    };
    for (count, left_out) in [(0, 0), (3, 0), (3, 2)] {
        let stored = db.store_held_orders(giro, ReadHeldOrders { left_out, ..cut(count, 1_790_000_000) });
        assert_eq!(stored, HeldStored::LastKept);
        let HeldList::Read { orders: [_], complete: true, outdated: true, at: Timestamp(1_780_000_000) } =
            db.held_standing_orders(giro)
        else {
            panic!("the last list stays, with its time")
        };
        assert_eq!(db.held_orders_left_out(giro, HeldKind::StandingOrders), 0);
    }
    let failed = HeldAttempt { day: day(29), outcome: HeldOutcome::Failed };
    assert_eq!(db.held_orders_attempt(giro, HeldKind::StandingOrders), (Some(failed), 1));

    // In place of none, and of one that wasn't complete either.
    db.held_orders.clear();
    for count in [3, 2] {
        assert_eq!(db.store_held_orders(giro, cut(count, 1_790_000_000)), HeldStored::Stored);
        let HeldList::Read { orders, complete: false, outdated: false, .. } = db.held_standing_orders(giro) else {
            panic!("the new list")
        };
        assert_eq!(orders.len(), count);
    }
    // A complete one without orders names none that could seem gone.
    db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    assert_eq!(db.store_held_orders(giro, cut(2, 1_790_000_000)), HeldStored::Stored);
    assert!(matches!(db.held_standing_orders(giro), HeldList::Read { orders: [_, _], complete: false, .. }));
    // A complete one again.
    db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    assert!(db.held_standing_orders(giro).is_known_empty());
}

#[test]
fn a_sync_stops_asking_for_a_list_that_keeps_failing_or_wants_a_tan() {
    let Setup { mut db, giro, .. } = setup();
    let kind = HeldKind::StandingOrders;
    let asks = |db: &Database, on| db.asks_for_held_orders(giro, kind, day(on));
    let attempt = |db: &mut Database, on, outcome| {
        db.record_held_attempt(giro, FIRST, kind, HeldAttempt { day: day(on), outcome })
    };
    for on in [1, 2] {
        attempt(&mut db, on, HeldOutcome::Failed);
        assert_eq!([on, on + 1].map(|on| asks(&db, on)), [false, true], "not again on day {on}");
    }
    attempt(&mut db, 3, HeldOutcome::Failed);
    assert_eq!([3, 4, 9, 10].map(|on| asks(&db, on)), [false, false, false, true]);
    assert!(asks(&db, 2), "the clock was ahead when it failed");
    assert!(db.asks_for_held_orders(giro, HeldKind::ScheduledTransfers, day(3)), "the other list");
    attempt(&mut db, 10, HeldOutcome::Failed);
    assert_eq!([10, 16, 17].map(|on| asks(&db, on)), [false, false, true], "a week each time");

    db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
    assert!(asks(&db, 29), "fetched by hand");
    for outcome in [HeldOutcome::NeedsTan, HeldOutcome::NotOffered] {
        attempt(&mut db, 29, outcome);
        assert!(asks(&db, 29), "{outcome:?}: asking costs nobody a TAN");
    }
}

/// A TAN the user skipped is asked for again on the next day, however often.
#[test]
fn a_sync_asks_for_a_skipped_list_again_on_the_next_day() {
    let Setup { mut db, giro, .. } = setup();
    let kind = HeldKind::StandingOrders;
    db.set_held_fetching(giro, HeldFetching::Always);
    for on in 1..=5 {
        db.record_held_attempt(giro, FIRST, kind, HeldAttempt { day: day(on), outcome: HeldOutcome::Declined });
        assert_eq!([on, on + 1].map(|on| db.asks_for_held_orders(giro, kind, day(on))), [false, true]);
        assert_eq!(db.held_orders_left_alone_until(giro, kind, day(on)), Some(day(on + 1)));
    }
    assert_eq!(db.held_orders_attempt(giro, kind).1, 0, "no failed day");
}

/// Not every bank announces a TAN: what one wanted is known until a list comes
/// that nobody could be asked a TAN for.
#[test]
fn a_bank_that_wanted_a_tan_is_remembered_until_it_wants_none() {
    let kinds = [HeldKind::StandingOrders, HeldKind::ScheduledTransfers];
    for (kind, other) in [(kinds[0], kinds[1]), (kinds[1], kinds[0])] {
        for outcome in [HeldOutcome::NeedsTan, HeldOutcome::Declined] {
            let Setup { mut db, giro, .. } = setup();
            let needs = |db: &Database| [kind, other].map(|kind| db.held_orders_need_tan(giro, kind));
            let attempt = HeldAttempt { day: day(1), outcome };
            db.record_held_attempt(giro, FIRST + 1, kind, attempt);
            assert_eq!(needs(&db), [false, false], "another connection");
            db.record_held_attempt(giro, FIRST, kind, attempt);
            assert_eq!(needs(&db), [true, false]);
            db.record_held_attempt(giro, FIRST, other, HeldAttempt { outcome: HeldOutcome::Failed, ..attempt });
            db.store_held_orders(giro, read(HeldItems::StandingOrders(vec![])));
            db.set_held_fetching(giro, HeldFetching::Always);
            assert_eq!(needs(&db), [true, false], "{kind:?}: a list that came may have cost a TAN");

            db.note_held_orders_want_tan(giro, FIRST, other, true);
            db.note_held_orders_want_tan(giro, FIRST, kind, false);
            assert_eq!(needs(&db), [false, true]);
            db.note_held_orders_want_tan(giro, FIRST, other, false);
            let extras = &db.account_link(giro).unwrap().extras;
            assert_eq!(extras.get(keys::HELD_ORDERS_WANT_TAN), None);
            assert_eq!(db.held_fetching(giro), HeldFetching::Always, "the choice stays");
        }
    }
}

#[test]
fn the_user_chooses_when_the_lists_are_fetched() {
    let Setup { mut db, giro, second, .. } = setup();
    let kinds = [HeldKind::StandingOrders, HeldKind::ScheduledTransfers];
    assert_eq!(db.held_fetching(giro), HeldFetching::WithoutTan, "nobody chose");
    let name = |db: &Database| db.account_link(giro).unwrap().extras.text(keys::PRODUCT_NAME).map(str::to_owned);
    let before = name(&db);
    for (chosen, asks) in
        [(HeldFetching::ByHand, false), (HeldFetching::Always, true), (HeldFetching::WithoutTan, true)]
    {
        assert!(db.set_held_fetching(giro, chosen));
        assert!(!db.set_held_fetching(giro, chosen), "nothing changed");
        assert_eq!(db.held_fetching(giro), chosen);
        assert_eq!(kinds.map(|kind| db.asks_for_held_orders(giro, kind, day(29))), [asks; 2], "{chosen:?}");
        assert_eq!(db.held_fetching(second), HeldFetching::WithoutTan, "one account's choice");
        assert_eq!(name(&db), before, "what else the link keeps stays");
    }
    let cash = db.add_account("Bank", "Cash".to_string(), AccountType::Cash, Money::zero(Currency::EUR));
    assert!(!db.set_held_fetching(cash, HeldFetching::Always), "no bank");

    // A later version's choice asks nobody for a TAN.
    let link = db.account_links.iter_mut().find(|link| link.account_id == giro).unwrap();
    let mut extras = BankExtras::builder();
    extras.put(keys::HELD_ORDERS_FETCHING, 3);
    link.extras = extras.build();
    assert_eq!(db.held_fetching(giro), HeldFetching::WithoutTan);
}

/// The choice is the user's: nothing a bank helper sends may hold it.
#[test]
fn no_bank_can_set_when_the_lists_are_fetched() {
    let Setup { mut db, giro, .. } = setup();
    db.set_held_fetching(giro, HeldFetching::Always);
    let extras = &db.account_link(giro).unwrap().extras;
    for scope in [Scope::Account, Scope::Transaction, Scope::Statement, Scope::Order] {
        let mut sent = BankExtras::builder();
        sent.put(keys::HELD_ORDERS_FETCHING, 2);
        assert!(sent.build().check(scope).is_err(), "{scope:?}");
        let kept = extras.updated(scope, &BankExtras::default());
        assert_eq!(kept.get(keys::HELD_ORDERS_FETCHING), Some(1), "{scope:?}");
    }
}

/// The choice belongs to the link: it stays when the same one is made again,
/// and goes with it.
#[test]
fn the_choice_goes_with_the_link() {
    let chosen = || {
        let mut setup = setup();
        setup.db.set_held_fetching(setup.giro, HeldFetching::Always);
        setup
    };
    let Setup { mut db, first, other, giro, second } = chosen();
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Link(giro))]).unwrap();
    assert_eq!(db.held_fetching(giro), HeldFetching::Always);
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Skip)]).unwrap();
    assert_eq!(db.held_fetching(giro), HeldFetching::WithoutTan);
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Link(giro))]).unwrap();
    assert_eq!(db.held_fetching(giro), HeldFetching::WithoutTan, "a new link");

    let Setup { mut db, .. } = chosen();
    db.switch_account_source(giro, other, &remote(GIRO), crate::SwitchStart::From(day(29))).unwrap();
    assert_eq!(db.held_fetching(giro), HeldFetching::WithoutTan, "another bank");

    let Setup { mut db, .. } = chosen();
    let decisions = [(remote(GIRO), LinkDecision::Link(second)), (remote(SECOND), LinkDecision::Link(giro))];
    db.link_bank_accounts(first, &decisions).unwrap();
    assert_eq!([giro, second].map(|account| db.held_fetching(account)), [HeldFetching::WithoutTan; 2]);
}

/// The account went to another connection while the list was read: it is the
/// old bank's.
#[test]
fn a_list_of_a_connection_the_account_left_is_not_kept() {
    let Setup { mut db, first, other, giro, .. } = setup();
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Skip)]).unwrap();
    let late = |db: &mut Database| {
        let orders = HeldItems::StandingOrders(vec![standing_order(None)]);
        assert_eq!(db.store_held_orders(giro, read(orders)), HeldStored::NotLinked);
        let attempt = HeldAttempt { day: day(1), outcome: HeldOutcome::Declined };
        db.record_held_attempt(giro, FIRST, HeldKind::StandingOrders, attempt);
        assert_eq!(db.held_standing_orders(giro), HeldList::NeverRead);
        assert_eq!(db.held_orders_attempt(giro, HeldKind::StandingOrders), (None, 0));
    };
    late(&mut db);
    db.link_bank_accounts(other, &[(remote(GIRO), LinkDecision::Link(giro))]).unwrap();
    late(&mut db);
    let now = ReadHeldOrders { connection_id: other, ..read(HeldItems::StandingOrders(vec![])) };
    assert_eq!(db.store_held_orders(giro, now), HeldStored::Stored);
}

#[test]
fn an_account_without_a_bank_has_no_list() {
    let Setup { mut db, .. } = setup();
    let cash = db.add_account("Bank", "Cash".to_string(), AccountType::Cash, Money::zero(Currency::EUR));
    assert_eq!(db.store_held_orders(cash, read(HeldItems::StandingOrders(vec![]))), HeldStored::NotLinked);
    let attempt = HeldAttempt { day: day(1), outcome: HeldOutcome::Failed };
    db.record_held_attempt(cash, FIRST, HeldKind::StandingOrders, attempt);
    assert_eq!(db.held_orders_attempt(cash, HeldKind::StandingOrders), (None, 0));
}

#[test]
fn lists_go_with_their_account() {
    let Setup { mut db, giro, second, .. } = setup();
    db.remove_account(giro);
    assert_eq!(listed(&db), [second, second]);
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

#[test]
fn lists_go_with_their_connection() {
    let Setup { mut db, first, other, .. } = setup();
    db.remove_bank_connection(other);
    assert_eq!(listed(&db).len(), 4);
    db.remove_bank_connection(first);
    assert_eq!(listed(&db), [0; 0]);
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

#[test]
fn lists_go_with_a_link_the_user_removes() {
    let Setup { mut db, first, second, .. } = setup();
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Skip)]).unwrap();
    assert_eq!(listed(&db), [second, second]);
    assert!(db.consistency_report().is_clean(), "{}", db.consistency_report());
}

#[test]
fn lists_go_when_the_bank_account_is_linked_to_another_account() {
    let Setup { mut db, first, second, .. } = setup();
    let decision = LinkDecision::Create { group: "Bank".to_string(), name: "New".to_string() };
    let new = db.link_bank_accounts(first, &[(remote(GIRO), decision)]).unwrap()[0].unwrap();
    assert_eq!(listed(&db), [second, second]);
    assert_eq!(db.held_standing_orders(new), HeldList::NeverRead);
    assert_eq!(db.account_link(new).unwrap().extras, BankExtras::default());
}

/// Two bank accounts that change places through the same connection: each
/// Kontofux account's lists were the other bank account's.
#[test]
fn lists_go_when_two_links_change_places() {
    let Setup { mut db, first, giro, second, .. } = setup();
    let decisions = [(remote(GIRO), LinkDecision::Link(second)), (remote(SECOND), LinkDecision::Link(giro))];
    db.link_bank_accounts(first, &decisions).unwrap();
    assert_eq!(listed(&db), [0; 0]);
    assert!(db.account_links.iter().all(|link| link.extras == BankExtras::default()));
}

#[test]
fn lists_go_when_the_account_switches_to_another_source() {
    let Setup { mut db, other, giro, second, .. } = setup();
    db.switch_account_source(giro, other, &remote(GIRO), crate::SwitchStart::From(day(29))).unwrap();
    assert_eq!(db.account_link(giro).unwrap().connection_id, other);
    assert_eq!(listed(&db), [second, second]);
    assert_eq!(db.account_link(giro).unwrap().extras, BankExtras::default());
}

#[test]
fn lists_stay_when_the_same_link_is_made_again() {
    let Setup { mut db, first, giro, .. } = setup();
    let before = db.clone();
    db.link_bank_accounts(first, &[(remote(GIRO), LinkDecision::Link(giro))]).unwrap();
    assert_eq!(db.held_orders, before.held_orders);
    assert_eq!(db.account_link(giro), before.account_link(giro), "with what the bank said about its services");
}

#[test]
fn a_restored_backups_lists_are_outdated() {
    let Setup { mut db, giro, second, .. } = setup();
    assert_eq!(db.settle_after_restore(Timestamp(1_780_000_500)), 0, "no orders");
    for account in [giro, second] {
        assert!(matches!(db.held_standing_orders(account), HeldList::Read { outdated: true, .. }));
        assert!(matches!(db.held_scheduled_transfers(account), HeldList::Read { outdated: true, .. }));
    }
}

const SENT_AT: Timestamp = Timestamp(1_780_000_100);

/// Orders of each kind that may change a list, and one that doesn't.
fn orders_by_list() -> Vec<(PaymentOrderKind, Option<HeldKind>)> {
    let ListedStandingOrder { payment: paid, schedule, .. } = standing_order(None);
    let held = HeldStandingOrder { backend_ref: "STO-1".into(), payment: paid, schedule: schedule.clone() };
    let transfer = HeldTransfer { backend_ref: "CSE-1".into(), payment: payment(), execution_date: day(20) };
    let change =
        PaymentOrderKind::StandingOrderChange { held: held.clone(), schedule: schedule.clone(), effective: None };
    let suspension = PaymentOrderKind::StandingOrderSuspension {
        held: held.clone(),
        suspension: StandingOrderSuspension::Executions(1),
    };
    let (standing, scheduled) = (Some(HeldKind::StandingOrders), Some(HeldKind::ScheduledTransfers));
    vec![
        (PaymentOrderKind::StandingOrder(schedule), standing),
        (change, standing),
        (suspension, standing),
        (PaymentOrderKind::StandingOrderDeletion { held, effective: None }, standing),
        // The sample order has a date.
        (PaymentOrderKind::Transfer, scheduled),
        (PaymentOrderKind::InternalTransfer, scheduled),
        (PaymentOrderKind::ScheduledTransferChange { held: transfer.clone() }, scheduled),
        (PaymentOrderKind::ScheduledTransferDeletion { held: transfer }, scheduled),
        (PaymentOrderKind::InstantTransfer, None),
    ]
}

/// The lists that are outdated, by account and kind.
fn outdated(db: &Database) -> Vec<(u64, HeldKind)> {
    db.held_orders.iter().filter(|held| held.outdated).map(HeldOrders::key).collect()
}

/// Reads every list again.
fn refresh(db: &mut Database) {
    for held in &mut db.held_orders {
        held.outdated = false;
    }
}

/// The one change that stores an order as being sent marks its list: a
/// crash after it never leaves the old list looking right.
#[test]
fn an_order_being_sent_outdates_the_list_it_may_change() {
    for (kind, changes) in orders_by_list() {
        let Setup { mut db, giro, .. } = setup();
        let ready = vec![PaymentOrderEvent { at: SENT_AT, state: PaymentOrderState::Validated }];
        let mut order = PaymentOrder::sample(0, kind.clone(), None, ready);
        order.set_account_for_tests(giro);
        order.set_matched_for_tests(None);
        let expected: Vec<_> = changes.map(|list| (giro, list)).into_iter().collect();

        let id = db.add_payment_order(order.clone(), SENT_AT).unwrap();
        assert_eq!(outdated(&db), expected, "sending {kind:?}");

        let mut doubt = db.clone();
        refresh(&mut doubt);
        doubt.record_payment_in_doubt(id, SENT_AT).unwrap();
        assert_eq!(outdated(&doubt), expected, "in doubt {kind:?}");
        refresh(&mut doubt);
        assert_eq!(doubt.confirm_payment_accepted(id, SENT_AT), Ok(true));
        assert_eq!(outdated(&doubt), expected, "accepted after all {kind:?}");
        refresh(&mut doubt);
        assert_eq!(doubt.confirm_payment_accepted(id, SENT_AT), Ok(false));
        assert_eq!(outdated(&doubt), [], "nothing new {kind:?}");

        // A sync that read the list before the bank had the order may end
        // between the sending and its outcome, or before a crash.
        let outcome = |state| PaymentOutcome {
            state,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: BankExtras::default(),
        };
        for state in [PaymentOrderState::Accepted, PaymentOrderState::Unknown] {
            let mut sent = db.clone();
            refresh(&mut sent);
            sent.record_payment_outcome(id, outcome(state.clone()), SENT_AT).unwrap();
            assert_eq!(outdated(&sent), expected, "{state:?} {kind:?}");
        }
        let mut crashed = db.clone();
        refresh(&mut crashed);
        assert_eq!(crashed.recover_interrupted_payments(SENT_AT), [id]);
        assert_eq!(outdated(&crashed), expected, "interrupted {kind:?}");

        // What else may have outdated the list isn't kept: it stays marked.
        let refused = outcome(PaymentOrderState::Rejected { reason: None });
        db.record_payment_outcome(id, refused, SENT_AT).unwrap();
        assert_eq!(outdated(&db), expected, "refused {kind:?}");
    }
}

#[test]
fn an_order_that_is_not_stored_outdates_nothing() {
    let Setup { mut db, giro, .. } = setup();
    let entered = vec![PaymentOrderEvent { at: SENT_AT, state: PaymentOrderState::Draft }];
    let mut draft = PaymentOrder::sample(0, PaymentOrderKind::Transfer, None, entered);
    draft.set_account_for_tests(giro);
    assert!(db.add_payment_order(draft, SENT_AT).is_err());
    assert_eq!(outdated(&db), []);
}

/// A transfer without a date is executed at once: the bank never lists it.
#[test]
fn a_transfer_without_a_date_outdates_nothing() {
    let Setup { mut db, giro, .. } = setup();
    let draft = PaymentDraft {
        account_id: giro,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: GIRO.into(),
        payee_bic: None,
        amount: eur(100),
        purpose: "Miete".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: day(29), instant_transfers: false, dated_transfers: false };
    let order = PaymentOrder::validate_draft(&draft, rules, || "KFX1".into(), SENT_AT).unwrap();
    db.add_payment_order(order, SENT_AT).unwrap();
    assert_eq!(outdated(&db), []);
}

#[test]
fn a_second_list_of_a_kind_is_reported_and_ignored() {
    use crate::consistency::Inconsistency;
    let Setup { mut db, giro, .. } = setup();
    let second = HeldOrders { items: HeldItems::StandingOrders(vec![]), ..db.held_orders[0].clone() };
    db.held_orders.insert(1, second);
    assert!(matches!(db.held_standing_orders(giro), HeldList::Read { orders: [_], .. }));
    assert_eq!(db.consistency_report().count(Inconsistency::DuplicateHeldOrders), 1);
    assert_eq!(db.consistency_report().total(), 1);
}

#[test]
fn debug_output_shows_no_payee() {
    let shown = format!("{:?} {:?}", every_form(), read(HeldItems::StandingOrders(vec![standing_order(None)])));
    assert!(shown.contains("StandingOrders(4)"), "{shown}");
    for secret in ["Erika", "DE00", "DEMODEFF", "Unterhalt", "KFX", "STO-1", "CSE-1", "ORDER-1"] {
        assert!(!shown.contains(secret), "{secret} in {shown}");
    }
}
