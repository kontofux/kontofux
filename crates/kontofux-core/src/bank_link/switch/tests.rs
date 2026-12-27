/* bank_link/switch/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::{
    AccountType, BackendId, BankConnection, ConnectionKind, Currency, DoubtReason, FinTsPinTan, LinkProposal, LinkedAt,
    Money, PaymentDraft, PaymentOrder, PaymentOrderKind, PaymentOrderState, PaymentOutcome, PaymentRules,
    StatementFetch, StatementSchedule, Timestamp, TrackedOrder, Transaction,
};

const IBAN: &str = "DE02120300000000202051";
const OTHER_IBAN: &str = "DE89370400440532013000";

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

fn kind(bank_code: &str) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: bank_code.into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

fn remote(backend_ref: &str, iban: Option<&str>) -> BankAccount {
    BankAccount {
        backend_ref: Some(backend_ref.into()),
        iban: iban.map(Into::into),
        currency: Some(Currency::EUR),
        account_type: Some(AccountType::Checking),
        ..BankAccount::default()
    }
}

/// Two connections: the bank's own login keeps "Giro" (synced through
/// the 20th) and "Savings" up to date; a second source reports Giro too.
struct Setup {
    db: Database,
    bank: u64,
    second: u64,
    giro: u64,
    savings: u64,
}

fn setup() -> Setup {
    let mut db = Database::default();
    let backend = BackendId::new("fake").unwrap();
    let bank = db.add_bank_connection("Sparkasse".into(), kind("12030000"), backend.clone(), None);
    let second = db.add_bank_connection("Aggregator".into(), kind("99999999"), backend, None);
    let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    db.account_mut(giro).unwrap().iban = Some(IBAN.into());
    let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
    db.link_bank_accounts(
        bank,
        &[
            (remote("1", Some(IBAN)), LinkDecision::Link(giro)),
            (remote("2", Some(OTHER_IBAN)), LinkDecision::Link(savings)),
        ],
    )
    .unwrap();
    let link = db.account_links.iter_mut().find(|link| link.account_id == giro).unwrap();
    link.synced_through = Some(day(20));
    link.last_sync = Some(Timestamp(1_000));
    link.statement_fetch =
        StatementFetch { schedule: Some(StatementSchedule::EveryDays(7)), ..StatementFetch::default() };
    db.transactions.push(Transaction {
        id: 1,
        account_id: giro,
        amount: Money::zero(Currency::EUR),
        ..Default::default()
    });
    Setup { db, bank, second, giro, savings }
}

fn in_doubt(entry: &str, order_ref: Option<u64>) -> TrackedOrder {
    TrackedOrder {
        entry: entry.into(),
        order_ref,
        status: crate::TrackedStatus::InDoubt(DoubtReason::NoAnswer),
        recorded_at: Timestamp(1),
    }
}

/// A payment order from `account_id`, stored as being sent.
fn sending_order(db: &mut Database, account_id: u64) -> u64 {
    let draft = PaymentDraft {
        account_id,
        kind: PaymentOrderKind::Transfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: OTHER_IBAN.into(),
        payee_bic: None,
        amount: Money::from_minor(1_000, Currency::EUR),
        purpose: "Rent".into(),
        end_to_end_reference: Some(format!("REF-{account_id}")),
        requested_execution_date: None,
    };
    let rules = PaymentRules { today: day(20), instant_transfers: false, dated_transfers: false };
    let order = PaymentOrder::validate_draft(&draft, rules, || "KFXTEST".into(), Timestamp(1)).unwrap();
    db.add_payment_order(order, Timestamp(2)).unwrap()
}

fn connection(db: &mut Database, id: u64) -> &mut BankConnection {
    db.bank_connection_mut(id).unwrap()
}

// -- Proposals ------------------------------------------------------------------

#[test]
fn an_account_another_connection_keeps_up_to_date_is_named_with_it() {
    let s = setup();
    let elsewhere = LinkProposal::LinkedElsewhere {
        linked: vec![LinkedAt { account: s.giro, connection: s.bank }],
        unlinked: Vec::new(),
    };

    assert_eq!(
        s.db.propose_account_links(Some(s.second), &[remote("x", Some(IBAN))]),
        std::slice::from_ref(&elsewhere)
    );
    assert_eq!(s.db.propose_account_links(None, &[remote("x", Some(IBAN))]), [elsewhere], "also while set up");
    // Through its own connection it is linked, as before.
    assert_eq!(s.db.propose_account_links(Some(s.bank), &[remote("1", Some(IBAN))]), [LinkProposal::Linked(s.giro)]);
}

/// Another sub-account of one IBAN its own connection keeps up to date is
/// no account kept elsewhere.
#[test]
fn a_sub_account_of_its_own_connection_is_not_kept_elsewhere() {
    let mut s = setup();
    s.db.account_links.iter_mut().find(|link| link.account_id == s.giro).unwrap().sub_account_id = Some("00".into());
    let sub = BankAccount { sub_account_id: Some("01".into()), ..remote("3", Some(IBAN)) };

    assert_eq!(s.db.propose_account_links(Some(s.bank), &[sub]), [LinkProposal::New]);
}

#[test]
fn the_link_s_iban_or_the_account_s_names_it() {
    let mut s = setup();
    // The user changed the account's IBAN; the link still has the bank's.
    s.db.account_mut(s.giro).unwrap().iban = Some(OTHER_IBAN.into());
    let proposals = s.db.propose_account_links(Some(s.second), &[remote("x", Some(IBAN))]);
    assert!(matches!(&proposals[0], LinkProposal::LinkedElsewhere { linked, .. } if linked[0].account == s.giro));

    s.db.account_links.iter_mut().for_each(|link| link.iban = None);
    s.db.account_mut(s.giro).unwrap().iban = Some(IBAN.into());
    let proposals = s.db.propose_account_links(Some(s.second), &[remote("x", Some(IBAN))]);
    assert!(matches!(&proposals[0], LinkProposal::LinkedElsewhere { linked, .. } if linked[0].account == s.giro));
}

#[test]
fn an_account_kept_twice_is_named_twice_and_unlinked_matches_with_it() {
    let mut s = setup();
    let decision = LinkDecision::Separate { group: "Bank".into(), name: "Giro (2)".into(), original: s.giro };
    let copy = s.db.link_bank_accounts(s.second, &[(remote("x", Some(IBAN)), decision)]).unwrap()[0].unwrap();
    let third = s.db.add_bank_connection("Third".into(), kind("1"), BackendId::new("fake").unwrap(), None);

    let proposals = s.db.propose_account_links(Some(third), &[remote("y", Some(IBAN))]);

    let linked =
        vec![LinkedAt { account: s.giro, connection: s.bank }, LinkedAt { account: copy, connection: s.second }];
    assert_eq!(proposals, [LinkProposal::LinkedElsewhere { linked, unlinked: Vec::new() }]);

    // The copy's connection is gone: it is offered beside the original.
    s.db.remove_bank_connection(s.second);
    let proposals = s.db.propose_account_links(Some(third), &[remote("y", Some(IBAN))]);
    let linked = vec![LinkedAt { account: s.giro, connection: s.bank }];
    assert_eq!(proposals, [LinkProposal::LinkedElsewhere { linked, unlinked: vec![copy] }]);
}

#[test]
fn a_card_without_iban_like_one_kept_elsewhere_is_only_a_hint() {
    let mut s = setup();
    let card = s.db.add_account("Cards", "Visa".into(), AccountType::CreditCard, Money::zero(Currency::EUR));
    let card_remote = |number: &str, currency: Currency, kind: AccountType| BankAccount {
        account_number: Some(number.into()),
        currency: Some(currency),
        account_type: Some(kind),
        ..remote("c", None)
    };
    s.db.link_bank_accounts(
        s.bank,
        &[(card_remote("4871 **** **** 1234", Currency::EUR, AccountType::CreditCard), LinkDecision::Link(card))],
    )
    .unwrap();
    let maybe = |db: &Database, remote: BankAccount| db.propose_account_links(Some(s.second), &[remote]);

    let hint = LinkProposal::MaybeLinkedElsewhere(vec![LinkedAt { account: card, connection: s.bank }]);
    assert_eq!(maybe(&s.db, card_remote("XXXXXXXXXXXX1234", Currency::EUR, AccountType::CreditCard)), [hint]);
    let usd = Currency::new("USD").unwrap();
    for other in [
        card_remote("XXXXXXXXXXXX9234", Currency::EUR, AccountType::CreditCard),
        card_remote("XXXXXXXXXXXX1234", usd, AccountType::CreditCard),
        card_remote("XXXXXXXXXXXX1234", Currency::EUR, AccountType::Checking),
        card_remote("XXX234", Currency::EUR, AccountType::CreditCard),
    ] {
        assert_eq!(maybe(&s.db, other.clone()), [LinkProposal::New], "{other:?}");
    }
}

// -- Switching ------------------------------------------------------------------

#[test]
fn a_switch_moves_the_link_and_keeps_the_history_and_the_other_accounts() {
    let mut s = setup();
    let transactions = s.db.transactions.clone();

    s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue).unwrap();

    let link = s.db.account_link(s.giro).unwrap();
    assert_eq!((link.connection_id, link.source_start), (s.second, Some(day(21))));
    assert_eq!((link.synced_through, link.last_sync, link.services), (None, None, None), "a fresh start");
    assert_eq!(link.statement_fetch, StatementFetch::default(), "statements aren't fetched any more");
    assert_eq!(link.backend_ref.as_deref(), Some("x"));
    assert_eq!(s.db.account_link(s.savings).unwrap().connection_id, s.bank, "the bank keeps its other accounts");
    assert_eq!(s.db.account_links_of(s.bank).count(), 1);
    assert_eq!(s.db.transactions, transactions, "the history stays");
    assert!(s.db.bank_connection(s.bank).is_some());
}

#[test]
fn switching_back_is_the_same_and_continues_after_the_second_source() {
    let mut s = setup();
    s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue).unwrap();
    s.db.account_links.iter_mut().find(|link| link.account_id == s.giro).unwrap().synced_through = Some(day(28));

    let proposals = s.db.propose_account_links(Some(s.bank), &[remote("1", Some(IBAN))]);
    let linked = vec![LinkedAt { account: s.giro, connection: s.second }];
    assert_eq!(proposals, [LinkProposal::LinkedElsewhere { linked, unlinked: Vec::new() }]);
    s.db.switch_account_source(s.giro, s.bank, &remote("1", Some(IBAN)), SwitchStart::Continue).unwrap();

    let link = s.db.account_link(s.giro).unwrap();
    assert_eq!((link.connection_id, link.source_start), (s.bank, Some(day(29))));
    assert_eq!(s.db.account_links_of(s.second).count(), 0);
}

#[test]
fn an_account_whose_source_never_synced_starts_on_a_chosen_day() {
    let mut s = setup();
    s.db.account_links.iter_mut().for_each(|link| link.synced_through = None);
    assert_eq!(s.db.default_switch_start(s.giro, day(25)), SwitchStart::From(day(25)));
    let before = s.db.clone();

    let refused = s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue);
    assert_eq!(refused, Err(LinkError::InvalidSwitchStart(s.giro)), "nothing to continue after");
    assert_eq!(s.db, before);

    s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::From(day(1))).unwrap();
    assert_eq!(s.db.account_link(s.giro).unwrap().source_start, Some(day(1)));
}

#[test]
fn a_chosen_day_is_refused_where_the_source_synced() {
    let mut s = setup();
    assert_eq!(s.db.default_switch_start(s.giro, day(25)), SwitchStart::Continue);
    let before = s.db.clone();
    for chosen in [day(10), day(21), day(25)] {
        let refused = s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::From(chosen));
        assert_eq!(refused, Err(LinkError::InvalidSwitchStart(s.giro)), "{chosen}");
    }
    assert_eq!(s.db, before);
}

#[test]
fn switches_are_refused_for_securities_accounts() {
    let mut s = setup();
    let check = |db: &Database, remote: &BankAccount| db.switch_refusal(s.giro, Some(s.second), remote);
    assert_eq!(check(&s.db, &remote("x", Some(IBAN))), None);

    let depot_remote = BankAccount { account_type: Some(AccountType::Depot), ..remote("x", Some(IBAN)) };
    assert_eq!(check(&s.db, &depot_remote), Some(SwitchRefusal::Depot), "reported as one");
    s.db.account_links.iter_mut().find(|l| l.account_id == s.giro).unwrap().depot_synced_through = Some(day(1));
    assert_eq!(check(&s.db, &remote("x", Some(IBAN))), Some(SwitchRefusal::Depot), "synced as one");
    s.db.account_links.iter_mut().find(|l| l.account_id == s.giro).unwrap().depot_synced_through = None;
    s.db.account_mut(s.giro).unwrap().account_type = AccountType::Depot;
    assert_eq!(check(&s.db, &remote("x", Some(IBAN))), Some(SwitchRefusal::Depot), "one in Kontofux");

    let before = s.db.clone();
    let refused = s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue);
    assert_eq!(refused, Err(LinkError::SwitchRefused(s.giro, SwitchRefusal::Depot)));
    assert_eq!(s.db, before);
}

#[test]
fn switches_are_refused_while_a_payment_from_the_account_is_open() {
    let mut s = setup();
    let order = sending_order(&mut s.db, s.giro);
    let check = |db: &Database| db.switch_refusal(s.giro, Some(s.second), &remote("x", Some(IBAN)));
    assert_eq!(check(&s.db), Some(SwitchRefusal::PaymentOpen), "being sent");

    s.db.record_payment_in_doubt(order, Timestamp(3)).unwrap();
    assert_eq!(check(&s.db), Some(SwitchRefusal::PaymentOpen), "outcome unknown");
    let before = s.db.clone();
    let refused = s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue);
    assert_eq!(refused, Err(LinkError::SwitchRefused(s.giro, SwitchRefusal::PaymentOpen)));
    assert_eq!(s.db, before);

    s.db.resolve_unknown_payment(order, true, Timestamp(4)).unwrap();
    assert_eq!(check(&s.db), None, "the history of finished orders stays");
    // Another account's open order doesn't hold this one back.
    sending_order(&mut s.db, s.savings);
    assert_eq!(check(&s.db), None);
}

#[test]
fn a_sent_order_is_left_alone_by_the_payment_check_once_answered() {
    let mut s = setup();
    let order = sending_order(&mut s.db, s.giro);
    let accepted = PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: None,
        extras: Default::default(),
    };
    s.db.record_payment_outcome(order, accepted, Timestamp(3)).unwrap();
    assert_eq!(s.db.switch_refusal(s.giro, Some(s.second), &remote("x", Some(IBAN))), None);
}

#[test]
fn switches_are_refused_while_an_order_at_the_old_connection_is_in_doubt() {
    let mut s = setup();
    let check = |db: &Database| db.switch_refusal(s.giro, Some(s.second), &remote("x", Some(IBAN)));
    let other_order = sending_order(&mut s.db, s.savings);
    s.db.record_payment_in_doubt(other_order, Timestamp(3)).unwrap();
    s.db.resolve_unknown_payment(other_order, false, Timestamp(4)).unwrap();

    connection(&mut s.db, s.bank).tracked_orders.push(in_doubt("e1", None));
    assert_eq!(check(&s.db), Some(SwitchRefusal::OrderInDoubt), "an order of unknown account");
    connection(&mut s.db, s.bank).settled_orders.push("e1".into());
    assert_eq!(check(&s.db), None, "settled");

    connection(&mut s.db, s.bank).tracked_orders.push(in_doubt("e2", Some(other_order)));
    assert_eq!(check(&s.db), None, "another account's order");
    connection(&mut s.db, s.bank).tracked_orders.push(in_doubt("e3", Some(999)));
    assert_eq!(check(&s.db), Some(SwitchRefusal::OrderInDoubt), "an order Kontofux doesn't have");

    // An accepted order is settled as far as the switch goes.
    connection(&mut s.db, s.bank).settled_orders.push("e3".into());
    let accepted = TrackedOrder { status: crate::TrackedStatus::Accepted, ..in_doubt("e5", None) };
    connection(&mut s.db, s.bank).tracked_orders.push(accepted);
    assert_eq!(check(&s.db), None, "accepted");

    // One of this account's own orders, finished in Kontofux, in doubt at
    // the bank.
    let own = sending_order(&mut s.db, s.giro);
    s.db.record_payment_in_doubt(own, Timestamp(3)).unwrap();
    s.db.resolve_unknown_payment(own, true, Timestamp(4)).unwrap();
    connection(&mut s.db, s.bank).tracked_orders.push(in_doubt("e6", Some(own)));
    assert_eq!(check(&s.db), Some(SwitchRefusal::OrderInDoubt), "this account's order");
    connection(&mut s.db, s.bank).settled_orders.push("e6".into());

    // At the new connection it doesn't matter.
    connection(&mut s.db, s.second).tracked_orders.push(in_doubt("e4", None));
    assert_eq!(check(&s.db), None);
}

#[test]
fn only_an_account_another_connection_keeps_can_switch() {
    let mut s = setup();
    let unlinked = s.db.add_account("Bank", "Cash".into(), AccountType::Checking, Money::zero(Currency::EUR));
    assert_eq!(
        s.db.switch_refusal(unlinked, Some(s.second), &remote("x", None)),
        Some(SwitchRefusal::NotLinkedElsewhere)
    );
    assert_eq!(
        s.db.switch_refusal(s.giro, Some(s.bank), &remote("1", Some(IBAN))),
        Some(SwitchRefusal::NotLinkedElsewhere),
        "its own connection"
    );
}

#[test]
fn a_switch_is_one_target_among_the_decisions() {
    let mut s = setup();
    let before = s.db.clone();
    let switch = LinkDecision::Switch { account: s.giro, start: SwitchStart::Continue };
    let refused =
        s.db.link_bank_accounts(s.second, &[(remote("x", Some(IBAN)), switch.clone()), (remote("y", None), switch)]);
    assert_eq!(refused, Err(LinkError::DuplicateTarget(s.giro)));
    let usd = BankAccount { currency: Some(Currency::new("USD").unwrap()), ..remote("x", Some(IBAN)) };
    let refused = s.db.switch_account_source(s.giro, s.second, &usd, SwitchStart::Continue);
    assert_eq!(refused, Err(LinkError::CurrencyMismatch(s.giro)));
    assert_eq!(s.db, before);
}

// -- Keep as a Separate Account -------------------------------------------------

#[test]
fn a_separate_account_is_a_copy_of_the_original() {
    let mut s = setup();
    let separate = |original| LinkDecision::Separate { group: "Bank".into(), name: " Giro (2) ".into(), original };

    let copy = s.db.link_bank_accounts(s.second, &[(remote("x", Some(IBAN)), separate(s.giro))]).unwrap()[0].unwrap();

    assert_eq!(s.db.original_of(copy).map(|account| account.id), Some(s.giro));
    let account = s.db.account(copy).unwrap();
    assert_eq!((account.name.as_str(), account.iban.as_deref()), ("Giro (2)", Some(IBAN)));
    assert_eq!(s.db.account_link(copy).unwrap().connection_id, s.second);
    assert_eq!(s.db.account_link(s.giro).unwrap().connection_id, s.bank, "the original stays as it is");

    // A copy of the copy is one of the original.
    let third = s.db.add_bank_connection("Third".into(), kind("1"), BackendId::new("fake").unwrap(), None);
    let second = s.db.link_bank_accounts(third, &[(remote("y", Some(IBAN)), separate(copy))]).unwrap()[0].unwrap();
    assert_eq!(s.db.original_of(second).map(|account| account.id), Some(s.giro));

    let before = s.db.clone();
    let refused = s.db.link_bank_accounts(third, &[(remote("z", Some(IBAN)), separate(999))]);
    assert_eq!(refused, Err(LinkError::UnknownAccount(999)));
    let unnamed = LinkDecision::Separate { group: "Bank".into(), name: " ".into(), original: s.giro };
    assert_eq!(s.db.link_bank_accounts(third, &[(remote("z", Some(IBAN)), unnamed)]), Err(LinkError::EmptyName));
    assert_eq!(s.db, before);
}

// -- Review fixes ---------------------------------------------------------------

/// A pocket of another currency under the same IBAN, or a securities
/// account where a current account is kept, is another account.
#[test]
fn another_currency_or_kind_under_the_iban_is_a_new_account() {
    let s = setup();
    let usd = BankAccount { currency: Some(Currency::new("USD").unwrap()), ..remote("x", Some(IBAN)) };
    let depot = BankAccount { account_type: Some(AccountType::Depot), ..remote("y", Some(IBAN)) };
    let unknown = BankAccount { currency: None, account_type: None, ..remote("z", Some(IBAN)) };

    let proposals = s.db.propose_account_links(Some(s.second), &[usd, depot, unknown]);

    assert_eq!(proposals[..2], [LinkProposal::New, LinkProposal::New]);
    assert!(matches!(proposals[2], LinkProposal::LinkedElsewhere { .. }), "what isn't known doesn't differ");
}

/// A bank books on the next business day: the switch goes on after the
/// latest booking, if that is later than the last day fetched (but not
/// beyond what is believable).
#[test]
fn a_switch_continues_after_the_latest_booking_of_the_earlier_source() {
    let mut s = setup();
    let booked = |id: u64, day: Date| Transaction {
        id,
        account_id: s.giro,
        amount: Money::from_minor(-100, Currency::EUR),
        booking_date: day,
        provenance: crate::TransactionProvenance {
            source: crate::TransactionSource::BankSync { connection_id: s.bank },
            ..Default::default()
        },
        ..Default::default()
    };
    s.db.transactions.push(booked(2, day(22)));
    assert_eq!(s.db.switch_day(s.giro, SwitchStart::Continue), Some(day(23)));
    // A booking of another source or still pending doesn't move it.
    let other = Transaction { provenance: Default::default(), ..booked(3, day(25)) };
    let pending = Transaction { status: crate::BookingStatus::Pending, ..booked(4, day(26)) };
    s.db.transactions.push(other);
    s.db.transactions.push(pending);
    assert_eq!(s.db.switch_day(s.giro, SwitchStart::Continue), Some(day(23)));
    // A date far ahead isn't believed: at most ten days after the last.
    s.db.transactions.push(booked(5, Date::new(2026, 8, 1).unwrap()));
    assert_eq!(s.db.switch_day(s.giro, SwitchStart::Continue), Some(day(31)));
}

/// Switching on from a source that never fetched a whole range leaves no
/// days to no source: from the day it took over itself, or after its
/// latest booking, whichever is earlier; never after today.
#[test]
fn switching_on_from_a_source_that_never_synced_starts_where_it_did() {
    let mut s = setup();
    s.db.switch_account_source(s.giro, s.second, &remote("x", Some(IBAN)), SwitchStart::Continue).unwrap();
    assert_eq!(s.db.default_switch_start(s.giro, day(30)), SwitchStart::From(day(21)), "its first day");
    assert_eq!(s.db.default_switch_start(s.giro, day(18)), SwitchStart::From(day(18)), "never after today");

    // Without a first day of its own: after its latest booking.
    s.db.account_links.iter_mut().for_each(|link| link.source_start = None);
    let booking = Transaction {
        id: 7,
        account_id: s.giro,
        booking_date: day(24),
        provenance: crate::TransactionProvenance {
            source: crate::TransactionSource::BankSync { connection_id: s.second },
            ..Default::default()
        },
        ..Default::default()
    };
    s.db.transactions.push(booking);
    assert_eq!(s.db.default_switch_start(s.giro, day(30)), SwitchStart::From(day(25)));
    s.db.account_links.iter_mut().for_each(|link| link.source_start = Some(day(21)));
    assert_eq!(s.db.default_switch_start(s.giro, day(30)), SwitchStart::From(day(21)), "whichever is earlier");
}
