/* sync/tests/pending.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Pending entries a bank names only in a list of its own
//! (`crate::sync::pending`).

use super::super::pending::{Replaces, MAX_PENDING_DAYS};
use super::*;

const WITH_BOOKED: PendingReport = PendingReport::WithBooked;
const LISTED: PendingReport = PendingReport::Listed;
/// The states in which it isn't known what is on the list.
const NOT_KNOWN: [PendingReport; 2] = [PendingReport::Unknown, PendingReport::NeedsTan];

/// A sync on `today` of the ten days up to it, with what it knows of the
/// pending entries.
fn on(account: u64, today: Date, pending: PendingReport, entries: Vec<Transaction>) -> SyncBatch {
    let mut batch = batch(account, entries);
    batch.fetched_on = today;
    batch.transactions =
        batch.transactions.map(|read| SyncedTransactions { from: today.add_days(-10), to: today, pending, ..read });
    batch
}

fn sync(db: &mut Database, account: u64, date: Date, report: PendingReport, entries: Vec<Transaction>) -> SyncSummary {
    db.apply_sync_batch(on(account, date, report, entries)).unwrap()
}

/// Who is stored as pending.
fn still_pending(db: &Database) -> Vec<&str> {
    let mut names: Vec<_> =
        db.transactions.iter().filter(|tx| !tx.status.is_booked()).map(|tx| tx.counterparty.as_str()).collect();
    names.sort_unstable();
    names
}

fn comment_on(db: &mut Database, counterparty: &str) {
    let id = find(db, counterparty)[0].id;
    db.transaction_mut(id).unwrap().comment = Some("mine".into());
}

#[test]
fn a_complete_list_replaces_what_was_pending_whatever_its_day() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(20), LISTED, vec![pending("Hotel", -20_000, day(2)), pending("Cafe", -420, day(19))]);
    assert_eq!(still_pending(&db), ["Cafe", "Hotel"]);

    let summary = sync(&mut db, account, day(20), LISTED, vec![pending("Cafe", -420, day(19))]);

    assert_eq!((summary.removed_pending, summary.updated_pending, summary.new_transactions), (1, 1, 0));
    assert_eq!(still_pending(&db), ["Cafe"], "a list knows no range");
    let summary = sync(&mut db, account, day(20), LISTED, vec![]);
    assert_eq!((summary.removed_pending, still_pending(&db).len()), (1, 0), "asked, and none there");
}

#[test]
fn a_statement_that_names_none_says_nothing_about_the_list() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(20), LISTED, vec![pending("Listed", -100, day(19))]);
    sync(&mut db, account, day(20), WITH_BOOKED, vec![booked("Shop", -1, day(18), None)]);
    assert_eq!(still_pending(&db), ["Listed"]);

    // One it does name is as good as the list, and its entries are its own.
    sync(&mut db, account, day(20), WITH_BOOKED, vec![pending("Named", -200, day(19))]);
    assert_eq!(still_pending(&db), ["Named"]);
    sync(&mut db, account, day(20), WITH_BOOKED, vec![]);
    assert!(still_pending(&db).is_empty(), "as before there were lists");
}

/// An entry both name is the one it was named by last.
#[test]
fn an_entry_the_statement_names_again_no_longer_counts_as_listed() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(20), LISTED, vec![pending("Cafe", -100, day(19))]);
    comment_on(&mut db, "Cafe");
    sync(&mut db, account, day(20), WITH_BOOKED, vec![pending("Cafe", -100, day(19))]);
    let cafe = find(&db, "Cafe");
    assert_eq!((cafe.len(), cafe[0].comment.as_deref()), (1, Some("mine")));
    assert!(!cafe[0].extras.has(keys::FROM_PENDING_LIST));
}

#[test]
fn a_list_that_did_not_come_leaves_what_it_named() {
    for report in NOT_KNOWN {
        let (mut db, account) = setup();
        sync(&mut db, account, day(20), LISTED, vec![pending("Cafe", -100, day(19))]);

        // What a list with gaps had isn't taken.
        let entries = vec![booked("Shop", -1, day(18), None), pending("Part", -300, day(19))];
        let summary = sync(&mut db, account, day(21), report, entries);

        assert_eq!((summary.new_transactions, summary.removed_pending), (1, 0), "{report:?}");
        assert_eq!(still_pending(&db), ["Cafe"], "{report:?}");
        assert_eq!(db.account_link(account).unwrap().synced_through, Some(day(21)), "the booked ones are all there");
    }
}

/// A bank that names pending entries in its statement and has a list it keeps
/// back: 50 € reserved, 55 € booked (a tip) are one payment.
#[test]
fn what_the_statement_named_goes_with_a_statement_that_no_longer_does() {
    for report in [WITH_BOOKED, LISTED, PendingReport::Unknown, PendingReport::NeedsTan] {
        for (user, counterparty) in [(false, "RESTAURANT ROMA"), (true, "Restaurant")] {
            let (mut db, account) = setup();
            sync(&mut db, account, day(18), WITH_BOOKED, vec![pending("Restaurant", -5_000, day(18))]);
            if user {
                comment_on(&mut db, "Restaurant");
            }

            sync(&mut db, account, day(20), report, vec![booked(counterparty, -5_500, day(20), Some("B1"))]);

            let stored = of_account(&db, account);
            assert_eq!(stored.len(), 1, "{report:?}: once, also in the reports");
            assert!(stored[0].status.is_booked() && stored[0].amount == eur(-5_500), "{report:?}");
            assert_eq!(stored[0].comment.is_some(), user, "{report:?}");
        }
    }
}

/// The list names an entry whose booking has another amount until the next
/// one comes: only a complete list says that it is gone.
#[test]
fn a_listed_entry_booked_with_another_amount_goes_with_the_next_list() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(18), LISTED, vec![pending("Restaurant", -5_000, day(18))]);
    comment_on(&mut db, "Restaurant");
    sync(&mut db, account, day(20), LISTED, vec![booked("Restaurant", -5_500, day(20), Some("B1"))]);
    let stored = of_account(&db, account);
    assert_eq!((stored.len(), stored[0].amount, stored[0].comment.as_deref()), (1, eur(-5_500), Some("mine")));
}

#[test]
fn an_incomplete_report_drops_nothing_whatever_it_says_of_the_list() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(20), LISTED, vec![pending("Cafe", -420, day(19))]);
    for report in [WITH_BOOKED, LISTED, PendingReport::Unknown] {
        let mut batch = on(account, day(20), report, vec![pending("Other", -1, day(19))]);
        batch.transactions.as_mut().unwrap().complete = false;
        db.apply_sync_batch(batch).unwrap();
        assert_eq!(still_pending(&db), ["Cafe"], "its booking may be what is missing ({report:?})");
    }
}

#[test]
fn without_the_list_an_entry_goes_after_a_month() {
    let listed_on = day(1);
    let last = listed_on.add_days(MAX_PENDING_DAYS);
    for (report, first) in [(WITH_BOOKED, LISTED), (PendingReport::Unknown, LISTED), (PendingReport::NeedsTan, LISTED)]
    {
        let (mut db, account) = setup();
        let entries =
            vec![pending("Old", -100, listed_on), pending("Edited", -200, listed_on), pending("New", -300, last)];
        sync(&mut db, account, day(1), first, entries);
        comment_on(&mut db, "Edited");

        sync(&mut db, account, last, report, vec![]);
        assert_eq!(still_pending(&db), ["Edited", "New", "Old"], "{report:?}");
        let summary = sync(&mut db, account, last.add_days(1), report, vec![]);

        assert_eq!(still_pending(&db), ["Edited", "New"], "{report:?}: what the user added is never lost");
        assert_eq!((summary.removed_pending, summary.kept_pending), (1, 1));
    }
    // A list that came decides, not the age: also where the statement beside it
    // has gaps, so that it isn't applied.
    let (mut db, account) = setup();
    sync(&mut db, account, listed_on, LISTED, vec![pending("Old", -100, listed_on)]);
    let mut gaps = on(account, last.add_days(1), LISTED, vec![pending("Old", -100, listed_on)]);
    gaps.transactions.as_mut().unwrap().complete = false;
    db.apply_sync_batch(gaps).unwrap();
    assert_eq!(still_pending(&db), ["Old"]);
    // As long as the list names it, it stays.
    let (mut db, account) = setup();
    for today in [listed_on, last.add_days(60)] {
        sync(&mut db, account, today, LISTED, vec![pending("Old", -100, listed_on)]);
        assert_eq!(still_pending(&db), ["Old"]);
    }
}

/// A clock that is a year ahead for one sync: a list that comes then keeps
/// what it names, also what is older than a month by that clock. Without one
/// the rest goes, the next list brings it back, and what the user added to an
/// entry never goes.
#[test]
fn a_clock_that_was_ahead_loses_no_pending_entry_for_good() {
    let (mut db, account) = setup();
    let ahead = day(3).add_days(365);
    let list = || vec![pending("Hotel", -500, day(1)), pending("Garage", -700, day(2))];
    sync(&mut db, account, day(3), LISTED, list());
    comment_on(&mut db, "Garage");

    sync(&mut db, account, ahead, LISTED, list());
    assert_eq!(still_pending(&db), ["Garage", "Hotel"]);

    sync(&mut db, account, ahead, PendingReport::Unknown, vec![]);
    assert_eq!(still_pending(&db), ["Garage"]);

    // The clock is right again.
    sync(&mut db, account, day(4), LISTED, list());
    assert_eq!(still_pending(&db), ["Garage", "Hotel"]);
    assert_eq!(find(&db, "Garage")[0].comment.as_deref(), Some("mine"));
}

/// The rule itself, for what the flows above don't reach.
#[test]
fn what_a_batch_replaces() {
    let source = TransactionSource::BankSync { connection_id: CONNECTION };
    let entry = |listed: bool, source, status, date| {
        let mut extras = BankExtras::builder();
        extras.mark(keys::FROM_PENDING_LIST, listed);
        let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
        Transaction { extras: extras.build(), provenance, status, ..pending("x", -1, date) }
    };
    let rule = |report| Replaces {
        source,
        report,
        complete: true,
        names_some: false,
        from: day(10),
        source_from: day(5),
        today: day(20),
    };
    let listed = |date| entry(true, source, BookingStatus::Pending, date);
    assert!(rule(LISTED).covers(&listed(day(5))) && !rule(LISTED).covers(&listed(day(4))), "an earlier source's days");
    let named = |date| entry(false, source, BookingStatus::Pending, date);
    assert!(rule(LISTED).covers(&named(day(10))) && !rule(LISTED).covers(&named(day(9))), "the statement's range");
    let earlier = entry(true, TransactionSource::BankSync { connection_id: 9 }, BookingStatus::Pending, day(12));
    assert!(rule(WITH_BOOKED).covers(&earlier), "another connection's list says nothing any more");
    let future = entry(false, source, BookingStatus::Future, day(25));
    for report in NOT_KNOWN {
        assert!(rule(report).covers(&future) && rule(report).covers(&named(day(12))), "the statement decides");
        assert!(!rule(report).covers(&listed(day(12))));
        let partial = Replaces { names_some: true, ..rule(report) };
        assert!(!partial.covers(&listed(day(12))), "a part of the list");
    }
}

// -- From pending to booked --------------------------------------------------

#[test]
fn a_listed_entry_that_gets_booked_is_not_there_twice_whatever_became_of_the_list() {
    for report in [WITH_BOOKED, LISTED, PendingReport::Unknown, PendingReport::NeedsTan] {
        let (mut db, account) = setup();
        sync(&mut db, account, day(18), LISTED, vec![pending("Cafe", -420, day(18))]);
        comment_on(&mut db, "Cafe");

        // The statement words it differently (camt), the list was an MT942.
        let booking = Transaction { purpose: "CARD 1234".into(), ..booked("CAFE", -420, day(20), Some("B1")) };
        let summary = sync(&mut db, account, day(20), report, vec![booking]);

        assert_eq!((summary.new_transactions, summary.updated_pending), (0, 1), "{report:?}");
        let stored = of_account(&db, account);
        assert_eq!(stored.len(), 1, "{report:?}");
        assert!(stored[0].status.is_booked() && !stored[0].extras.has(keys::FROM_PENDING_LIST));
        assert_eq!(stored[0].comment.as_deref(), Some("mine"));
    }
}

/// "Sämtliche Vormerkposten des Tages": a bank may leave out what it listed
/// yesterday although it hasn't booked it yet.
#[test]
fn a_bank_that_lists_only_todays_items_gives_no_doubles_and_loses_no_comment() {
    let (mut db, account) = setup();
    sync(&mut db, account, day(18), LISTED, vec![pending("Cafe", -420, day(18)), pending("Kiosk", -100, day(18))]);
    comment_on(&mut db, "Cafe");

    sync(&mut db, account, day(19), LISTED, vec![pending("Shop", -300, day(19))]);
    assert_eq!(still_pending(&db), ["Cafe", "Shop"], "what the user commented stays");

    let bookings = vec![booked("Cafe", -420, day(20), Some("B1")), booked("Kiosk", -100, day(20), Some("B2"))];
    sync(&mut db, account, day(20), LISTED, bookings);

    let cafe = find(&db, "Cafe");
    assert_eq!((cafe.len(), cafe[0].comment.as_deref()), (1, Some("mine")));
    assert_eq!(find(&db, "Kiosk").len(), 1);
    assert!(still_pending(&db).is_empty());
}

#[test]
fn an_item_the_bank_still_lists_although_it_booked_it_is_there_once() {
    let with_reference = |tx| Transaction { end_to_end_reference: Some("E2E-1".into()), ..tx };
    let same_text = Transaction { purpose: "pending".into(), ..booked("Cafe", -420, day(19), None) };
    let cases = [
        (
            "reference",
            with_reference(pending("ACME", -420, day(18))),
            with_reference(booked("Acme Ltd", -420, day(19), None)),
        ),
        ("content", pending("Cafe", -420, day(19)), same_text),
        ("counterparty", pending("Cafe", -420, day(19)), booked("CAFE", -420, day(19), Some("B1"))),
    ];
    for (what, listed, booking) in cases {
        let (mut db, account) = setup();
        sync(&mut db, account, day(18), LISTED, vec![listed.clone()]);
        let id = of_account(&db, account)[0].id;
        db.transaction_mut(id).unwrap().comment = Some("mine".into());
        for _ in 0..2 {
            sync(&mut db, account, day(19), LISTED, vec![booking.clone(), listed.clone()]);
            let stored = of_account(&db, account);
            assert_eq!(stored.len(), 1, "{what}");
            assert!(stored[0].status.is_booked(), "{what}");
            assert_eq!(stored[0].comment.as_deref(), Some("mine"), "{what}");
        }
    }
}

#[test]
fn an_item_that_may_be_another_payment_stays_beside_a_booking() {
    let (mut db, account) = setup();
    let reference = |tx, reference: &str| Transaction { end_to_end_reference: Some(reference.into()), ..tx };
    let entries = vec![
        // Two coffees, one of them booked.
        booked("Cafe", -420, day(19), None),
        pending("Cafe", -420, day(19)),
        pending("Cafe", -420, day(19)),
        // The one of the day before, booked a day later than today's.
        booked("Kiosk", -100, day(20), None),
        pending("Kiosk", -100, day(19)),
        // Last month's rent, and this one's with the same reference.
        reference(booked("Rent", -80_000, day(11), None), "RENT"),
        reference(pending("Rent", -80_000, day(19)), "RENT"),
        // No reference at all, and another amount.
        reference(booked("A", -500, day(20), None), "NOTPROVIDED"),
        reference(pending("B", -500, day(19)), "NOTPROVIDED"),
        booked("Bar", -900, day(19), None),
        pending("Bar", -950, day(19)),
        // A booking stands for one item, however it is recognised.
        Transaction { purpose: "pending".into(), ..booked("Kino", -1_100, day(19), None) },
        pending("Kino", -1_100, day(19)),
        Transaction { purpose: "another film".into(), ..pending("Kino", -1_100, day(19)) },
        // Nobody named.
        booked("", -700, day(19), None),
        pending("", -700, day(19)),
    ];
    sync(&mut db, account, day(20), LISTED, entries.clone());
    assert_eq!(still_pending(&db), ["", "B", "Bar", "Cafe", "Kino", "Kiosk", "Rent"]);

    // With the booked ones a bank says both: nothing is taken out.
    let (mut db, account) = setup();
    sync(&mut db, account, day(20), WITH_BOOKED, entries);
    assert_eq!(still_pending(&db).len(), 9);
}

// -- The TAN ---------------------------------------------------------------------

#[test]
fn a_tan_for_the_list_is_news_once() {
    let (mut db, account) = setup();
    let news = |db: &mut Database, report| sync(db, account, day(20), report, vec![]).pending_list_needs_tan;
    assert!(news(&mut db, PendingReport::NeedsTan));
    for report in [PendingReport::NeedsTan, WITH_BOOKED, PendingReport::Unknown, PendingReport::NeedsTan] {
        assert!(!news(&mut db, report), "{report:?}");
    }
    // The bank gave it without one for a while.
    assert!(!news(&mut db, LISTED));
    assert!(news(&mut db, PendingReport::NeedsTan));
    assert_eq!(db.account(account).unwrap().balance, eur(50_000), "the note stays beside what the bank says");
}

// -- Not asking again right away -------------------------------------------------

/// Two accounts of one connection, and one of another.
fn three_accounts() -> (Database, [u64; 3]) {
    let (mut db, first) = setup();
    let kind = db.bank_connections[0].kind.clone();
    let other = db.add_bank_connection("Other".into(), kind, BackendId::new("fake").unwrap(), None);
    let mut add = |connection, backend_ref: &str| {
        let account = db.add_account("Bank", backend_ref.into(), AccountType::Checking, eur(100));
        let remote = BankAccount { backend_ref: Some(backend_ref.into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
        account
    };
    let ids = [first, add(CONNECTION, "2"), add(other, "3")];
    (db, ids)
}

/// Whether the bank is asked on `today` for the list of each account.
fn asked(db: &Database, accounts: [u64; 3], today: Date) -> [bool; 3] {
    accounts.map(|id| db.asks_for_pending_list(db.account_link(id).unwrap(), today))
}

fn fail(db: &mut Database, account: u64, today: Date, failure: PendingListFailure) {
    let mut batch = on(account, today, PendingReport::Unknown, vec![]);
    batch.transactions.as_mut().unwrap().pending_list_failure = Some(failure);
    db.apply_sync_batch(batch).unwrap();
}

#[test]
fn a_list_that_failed_is_not_asked_for_again_for_a_while() {
    let days = |failure| match failure {
        PendingListFailure::Refused | PendingListFailure::ConnectionLost | PendingListFailure::DialogEnded => 1,
        PendingListFailure::LoginRefused => 7,
    };
    for failure in [
        PendingListFailure::Refused,
        PendingListFailure::ConnectionLost,
        PendingListFailure::DialogEnded,
        PendingListFailure::LoginRefused,
    ] {
        let (mut db, accounts) = three_accounts();
        assert_eq!(asked(&db, accounts, day(1)), [true; 3]);

        fail(&mut db, accounts[0], day(1), failure);

        // A refusal is about the account, the rest about the bank.
        let other = failure == PendingListFailure::Refused;
        for later in 0..days(failure) {
            assert_eq!(asked(&db, accounts, day(1).add_days(later)), [false, other, true], "{failure:?} {later}");
        }
        assert_eq!(asked(&db, accounts, day(1).add_days(days(failure))), [true; 3], "{failure:?}");
        // The clock was ahead when it failed.
        assert_eq!(asked(&db, accounts, day(1).add_days(-8)), [true; 3], "{failure:?}");
    }
}

/// Once may be a trouble of that day; a bank that does it again does it with
/// every list. The connection's next account would only do it again, too.
#[test]
fn a_dialog_ended_again_without_a_list_in_between_pauses_for_a_week() {
    let pause = |db: &Database, accounts, from: Date| {
        (0..20).find(|later| asked(db, accounts, from.add_days(*later))[0]).unwrap()
    };
    for before in [PendingListFailure::ConnectionLost, PendingListFailure::DialogEnded] {
        let (mut db, accounts) = three_accounts();
        fail(&mut db, accounts[0], day(1), before);
        assert_eq!(pause(&db, accounts, day(1)), 1, "{before:?}");
        fail(&mut db, accounts[1], day(5), PendingListFailure::DialogEnded);
        assert_eq!(pause(&db, accounts, day(5)), 7, "{before:?}");
        fail(&mut db, accounts[0], day(12), PendingListFailure::DialogEnded);
        assert_eq!(pause(&db, accounts, day(12)), 7, "{before:?}: and each time from then on");
        // A lost connection stays the network's.
        fail(&mut db, accounts[0], day(20), PendingListFailure::ConnectionLost);
        assert_eq!(pause(&db, accounts, day(20)), 1, "{before:?}");
        // A list that came: the next time is a first one.
        sync(&mut db, accounts[0], day(21), LISTED, vec![]);
        fail(&mut db, accounts[0], day(22), PendingListFailure::DialogEnded);
        assert_eq!(pause(&db, accounts, day(22)), 1, "{before:?}");
    }
    // One noted while the clock was ahead says nothing.
    let (mut db, accounts) = three_accounts();
    fail(&mut db, accounts[0], day(20), PendingListFailure::DialogEnded);
    fail(&mut db, accounts[0], day(1), PendingListFailure::DialogEnded);
    assert_eq!(pause(&db, accounts, day(1)), 1);
}

/// The first account's list comes every time, which says nothing about the
/// second one's: that one would cost a second login each day.
#[test]
fn a_dialog_ended_by_one_account_s_list_alone_pauses_for_a_week_too() {
    let (mut db, accounts) = three_accounts();
    let mut tried = Vec::new();
    for later in 0..16 {
        let today = day(1).add_days(later);
        if asked(&db, accounts, today)[..2] == [true; 2] {
            sync(&mut db, accounts[0], today, LISTED, vec![]);
            fail(&mut db, accounts[1], today, PendingListFailure::DialogEnded);
            tried.push(later);
        }
    }
    assert_eq!(tried, [0, 1, 8, 15]);
}

#[test]
fn a_list_that_came_ends_the_pause_and_nothing_else_does() {
    for failure in [PendingListFailure::Refused, PendingListFailure::DialogEnded, PendingListFailure::LoginRefused] {
        let (mut db, accounts) = three_accounts();
        fail(&mut db, accounts[0], day(1), failure);
        for report in [WITH_BOOKED, PendingReport::Unknown, PendingReport::NeedsTan] {
            sync(&mut db, accounts[0], day(1), report, vec![]);
            assert!(!asked(&db, accounts, day(1))[0], "{failure:?} {report:?}");
        }
        sync(&mut db, accounts[0], day(1), LISTED, vec![]);
        assert_eq!(asked(&db, accounts, day(1)), [true; 3], "{failure:?}");
        let noted = |extras: &BankExtras| extras.get(keys::PENDING_LIST_PAUSED_UNTIL).is_some();
        assert!(!db.accounts().any(|account| noted(&account.extras)));
        assert!(!db.bank_connections.iter().any(|connection| noted(&connection.extras)));
    }
}

/// The balance that comes with the next sync replaces what the bank said with
/// the last one, not this.
#[test]
fn the_pause_survives_the_next_balance_and_a_saved_file() {
    let (mut db, accounts) = three_accounts();
    fail(&mut db, accounts[0], day(1), PendingListFailure::Refused);
    fail(&mut db, accounts[1], day(1), PendingListFailure::DialogEnded);
    let bytes = crate::schema::encode(&db).unwrap();
    let mut db = crate::schema::decode(crate::schema::CURRENT_VERSION, &bytes).unwrap();
    let mut balance = batch(accounts[0], vec![]);
    balance.transactions = None;
    db.apply_sync_batch(balance).unwrap();
    assert!(db.account(accounts[0]).unwrap().extras.get(keys::PENDING_LIST_PAUSED_UNTIL).is_some());
    assert_eq!(asked(&db, accounts, day(1)), [false, false, true]);
}
