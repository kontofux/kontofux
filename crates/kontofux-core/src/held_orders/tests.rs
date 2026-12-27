/* held_orders/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::extras::keys;
use crate::{
    AccountType, Availability, BackendId, BankAccount, BankExtras, ConnectionKind, Currency, FinTsPinTan, HeldPayment,
    LinkDecision, ListedSuspension, Money, StandingOrderPeriod, StandingOrderSchedule, StandingOrderSuspension,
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

fn read(items: HeldItems) -> ReadHeldOrders {
    ReadHeldOrders { items, at: Timestamp(1_780_000_000), day: day(29), complete: true, left_out: 0 }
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
    let zero = Money::zero(Currency::EUR);
    let giro = db.add_account("Bank", "Giro".to_string(), AccountType::Checking, zero);
    let second = db.add_account("Bank", "Second".to_string(), AccountType::Checking, zero);
    let decisions = [(remote(GIRO), LinkDecision::Link(giro)), (remote(SECOND), LinkDecision::Link(second))];
    db.link_bank_accounts(first, &decisions).unwrap();
    for account in [giro, second] {
        assert!(db.store_held_orders(account, read(HeldItems::StandingOrders(vec![standing_order(None)]))));
        assert!(db.store_held_orders(account, read(HeldItems::ScheduledTransfers(vec![transfer()]))));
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
    db.store_held_orders(giro, ReadHeldOrders { complete: false, ..empty() });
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
        db.record_held_attempt(giro, kind, HeldAttempt { day: day(on), outcome });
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

#[test]
fn an_account_without_a_bank_has_no_list() {
    let Setup { mut db, .. } = setup();
    let cash = db.add_account("Bank", "Cash".to_string(), AccountType::Cash, Money::zero(Currency::EUR));
    assert!(!db.store_held_orders(cash, read(HeldItems::StandingOrders(vec![]))));
    let attempt = HeldAttempt { day: day(1), outcome: HeldOutcome::Failed };
    db.record_held_attempt(cash, HeldKind::StandingOrders, attempt);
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
