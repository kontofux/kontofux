/* sync/tests/completing.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What stored transactions learn from the same booking when it comes again.

use super::*;
use crate::extras::{keys, ExactAmount, Key};
use crate::BankExtras;

const IBAN: &str = "DE02120300000000202051";

fn said(key: Key<str>, text: &str) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras.text(key, text);
    extras.build()
}

/// The booking of `booked("Shop", …)` as a camt that says more has it.
fn detailed() -> Transaction {
    Transaction {
        counterparty_iban: Some(IBAN.into()),
        counterparty_bic: Some("BYLADEM1001".into()),
        booking_key: Some("NTRF".into()),
        customer_reference: Some("C-1".into()),
        transaction_code: Some("116".into()),
        purpose_code: Some("GDDS".into()),
        booking_text: Some("Transfer".into()),
        extras: said(keys::ULTIMATE_PARTY, "Bookshop"),
        ..booked("Shop", -1_000, day(12), Some("R1"))
    }
}

#[test]
fn a_booking_that_comes_again_with_more_completes_the_stored_one() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("R1"))])).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![detailed()])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates, summary.completed), (0, 1, 1));
    let shop = find(&db, "Shop")[0];
    assert_eq!(shop.extras.text(keys::ULTIMATE_PARTY), Some("Bookshop"));
    assert_eq!((shop.counterparty_bic.as_deref(), shop.booking_key.as_deref()), (Some("BYLADEM1001"), Some("NTRF")));
    assert_eq!(shop.customer_reference.as_deref(), Some("C-1"));
    // What recognises it, and what rules and reports read, stays.
    assert_eq!((&shop.counterparty_iban, &shop.transaction_code), (&None, &None));
    assert_eq!((&shop.purpose_code, &shop.booking_text), (&None, &None));
    assert_eq!(shop.extras.text(keys::LEARNED_IBAN), Some(IBAN), "the bank's, but apart");

    // Nothing more to learn: nothing is even copied.
    let before = db.transactions.clone();
    let again = db.apply_sync_batch(batch(account, vec![detailed()])).unwrap();
    assert_eq!((again.duplicates, again.completed), (1, 0));
    assert!(before.iter_shared().zip(db.transactions.iter_shared()).all(|(a, b)| Arc::ptr_eq(a, b)));
}

#[test]
fn what_the_first_source_said_stays_and_so_does_what_the_user_changed() {
    let (mut db, account) = setup();
    let first = Transaction {
        extras: said(keys::ULTIMATE_PARTY, "First"),
        counterparty_bic: Some("COBADEFFXXX".into()),
        ..booked("Shop", -1_000, day(12), None)
    };
    db.import_transactions(&file_statement(vec![first]), account, IMPORT_DAY, Timestamp(0));
    let id = find(&db, "Shop")[0].id;
    let tx = db.transaction_mut(id).unwrap();
    (tx.counterparty, tx.purpose, tx.amount) = ("Mine".into(), "Changed".into(), eur(-900));
    (tx.comment, tx.category_id, tx.checkmark) = (Some("Note".into()), Some(3), true);

    let mut entry = detailed();
    entry.provenance.bank_ref = None;
    entry.extras = {
        let mut extras = said(keys::ULTIMATE_PARTY, "Second").edit();
        extras.text(keys::BANK_NAME, "Other Bank");
        extras.build()
    };
    let summary = db.apply_sync_batch(batch(account, vec![entry])).unwrap();

    assert_eq!((summary.duplicates, summary.completed), (1, 1));
    let tx = db.transaction(id).unwrap();
    assert_eq!((&*tx.counterparty, &*tx.purpose, tx.amount), ("Mine", "Changed", eur(-900)));
    assert_eq!((tx.comment.as_deref(), tx.category_id, tx.checkmark), (Some("Note"), Some(3), true));
    assert_eq!(tx.counterparty_bic.as_deref(), Some("COBADEFFXXX"));
    assert_eq!(tx.extras.text(keys::ULTIMATE_PARTY), Some("First"));
    assert_eq!(tx.extras.text(keys::BANK_NAME), Some("Other Bank"));
    assert_eq!(tx.extras.text(keys::LEARNED_PURPOSE), None, "the user's own words, not a lost text");
}

/// A booking recognised across sources learns too, whichever came first.
#[test]
fn a_file_and_a_sync_complete_each_other() {
    for file_first in [true, false] {
        let (mut db, account) = setup();
        let from_file = Transaction {
            end_to_end_reference: Some("E2E-1".into()),
            extras: said(keys::ISO_CODE, "PMNT/ICDT/ESCT"),
            ..booked("Shop GmbH", -1_000, day(12), Some("ASR-1"))
        };
        let synced = Transaction {
            end_to_end_reference: Some("E2E-1".into()),
            extras: said(keys::ULTIMATE_PARTY, "Bookshop"),
            ..booked("SHOP", -1_000, day(12), Some("R1"))
        };
        for file in [file_first, !file_first] {
            if file {
                let statement = file_statement(vec![from_file.clone()]);
                let summary = db.import_transactions(&statement, account, IMPORT_DAY, Timestamp(0));
                assert_eq!((summary.imported, summary.completed), (usize::from(file_first), usize::from(!file_first)));
            } else {
                db.apply_sync_batch(batch(account, vec![synced.clone()])).unwrap();
            }
        }
        let [tx] = of_account(&db, account)[..] else { panic!() };
        assert_eq!(tx.extras.text(keys::ISO_CODE), Some("PMNT/ICDT/ESCT"));
        assert_eq!(tx.extras.text(keys::ULTIMATE_PARTY), Some("Bookshop"));
    }
}

#[test]
fn deleted_and_manual_transactions_learn_nothing() {
    let (mut db, account) = setup();
    db.add_transaction(account, booked("Shop", -1_000, day(12), None)).unwrap();
    db.apply_sync_batch(batch(account, vec![booked("Cafe", -420, day(13), Some("R2"))])).unwrap();
    let cafe = find(&db, "Cafe")[0].id;
    db.remove_transaction(cafe).unwrap();

    let again = Transaction { extras: said(keys::BANK_NAME, "B"), ..booked("Cafe", -420, day(13), Some("R2")) };
    let summary = db.apply_sync_batch(batch(account, vec![again])).unwrap();

    assert_eq!((summary.duplicates, summary.completed), (1, 0));
    assert!(find(&db, "Cafe").is_empty() && find(&db, "Shop")[0].extras.is_empty());
}

/// A preview says what the import then does; undoing it is undoing the
/// whole import.
#[test]
fn a_preview_counts_what_an_import_completes() {
    let (mut db, account) = setup();
    let entry = booked("Shop", -1_000, day(12), None);
    db.import_transactions(&file_statement(vec![entry]), account, IMPORT_DAY, Timestamp(0));
    let mut more = detailed();
    more.provenance.bank_ref = None;
    let statement = file_statement(vec![more]);

    let mut snapshot = db.account_snapshot(account).unwrap();
    let preview = snapshot.import_transactions(&statement, account, IMPORT_DAY, Timestamp(0));

    assert_eq!((preview.imported, preview.completed), (0, 1));
    assert!(find(&db, "Shop")[0].extras.is_empty());
    assert_eq!(db.import_transactions(&statement, account, IMPORT_DAY, Timestamp(0)), preview);
}

// -- From a pending entry to its booking -------------------------------------------

fn pending_abroad(minor: i64) -> Transaction {
    let mut extras = BankExtras::builder();
    extras
        .put(keys::ORIGINAL_AMOUNT, ExactAmount { value: "12.5".parse().unwrap(), currency: usd(0).currency() })
        .text(keys::ENTRY_REFERENCE, "P-1");
    Transaction { extras: extras.build(), ..pending("Hotel", minor, day(14)) }
}

#[test]
fn a_booking_inherits_what_only_its_pending_entry_said() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending_abroad(-1_150)])).unwrap();
    let booking = Transaction { extras: said(keys::BANK_NAME, "B"), ..booked("Hotel", -1_150, day(15), Some("R1")) };

    db.apply_sync_batch(batch(account, vec![booking])).unwrap();

    let [hotel] = find(&db, "Hotel")[..] else { panic!() };
    assert!(hotel.status.is_booked());
    assert!(hotel.extras.get(keys::ORIGINAL_AMOUNT).is_some() && hotel.extras.text(keys::BANK_NAME).is_some());
    assert_eq!(hotel.extras.text(keys::ENTRY_REFERENCE), None, "that of another entry");
}

/// A pending entry of 0.0.2 that learned what that version lost of it: the
/// booking reads its own text, and names its own IBAN.
#[test]
fn a_booking_keeps_its_own_purpose_and_iban_over_what_its_pending_entry_learned() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending_abroad(-1_150)])).unwrap();
    let id = find(&db, "Hotel")[0].id;
    let waiting = db.transaction_mut(id).unwrap();
    let mut extras = waiting.extras.edit();
    extras.text(keys::LEARNED_PURPOSE, "Room 7\nOld text").text(keys::LEARNED_IBAN, "DE02120300000000202051");
    waiting.extras = extras.build();
    let booking = |iban: Option<&str>| Transaction {
        purpose: "Room 7\nInvoice 12".into(),
        counterparty_iban: iban.map(Into::into),
        ..booked("Hotel", -1_150, day(15), Some("R1"))
    };
    let mut without_iban = db.clone();

    db.apply_sync_batch(batch(account, vec![booking(Some("DE89370400440532013000"))])).unwrap();
    without_iban.apply_sync_batch(batch(account, vec![booking(None)])).unwrap();

    let [hotel] = find(&db, "Hotel")[..] else { panic!() };
    assert_eq!(hotel.whole_purpose(), "Room 7\nInvoice 12");
    assert_eq!(hotel.extras.text(keys::LEARNED_IBAN), None);
    assert!(hotel.extras.get(keys::ORIGINAL_AMOUNT).is_some(), "what the bank said is inherited");
    let [hotel] = find(&without_iban, "Hotel")[..] else { panic!() };
    assert_eq!(hotel.extras.text(keys::LEARNED_IBAN), Some("DE02120300000000202051"));
}

/// With a tip, or another payment to the same hotel.
#[test]
fn a_booking_of_another_amount_inherits_nothing() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending_abroad(-1_150)])).unwrap();
    db.apply_sync_batch(batch(account, vec![booked("Hotel", -1_300, day(15), Some("R1"))])).unwrap();
    let [hotel] = find(&db, "Hotel")[..] else { panic!() };
    assert!(hotel.extras.is_empty());
}

// -- Once after an update ------------------------------------------------------------

#[test]
fn only_a_complete_read_ends_what_an_update_left_to_complete() {
    let (mut db, account) = setup();
    let due = |db: &Database| db.account_link(account).unwrap().backfill_due;
    db.account_links[0].backfill_due = true;

    let only_balance = SyncBatch { transactions: None, ..batch(account, vec![]) };
    db.apply_sync_batch(only_balance).unwrap();
    assert!(due(&db), "a balance alone");
    db.apply_sync_batch(incomplete(account, vec![])).unwrap();
    assert!(due(&db), "a part of the transactions");
    db.apply_sync_batch(batch(account, vec![])).unwrap();
    assert!(!due(&db));
}

#[test]
fn a_securities_account_needs_a_complete_read_of_its_movements() {
    let (mut db, _) = setup();
    let depot = db.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0));
    let remote = BankAccount { backend_ref: Some("2".into()), ..BankAccount::default() };
    db.link_bank_accounts(CONNECTION, &[(remote, LinkDecision::Link(depot))]).unwrap();
    let link = db.account_links.iter_mut().find(|link| link.account_id == depot).unwrap();
    link.backfill_due = true;
    let movements = |complete| {
        let movements =
            SyncedMovements { from: day(1), to: day(20), entries: vec![], complete, statements: Vec::new() };
        SyncBatch { transactions: None, security_movements: Some(movements), ..batch(depot, vec![]) }
    };

    // Transactions are none of its business.
    db.apply_sync_batch(batch(depot, vec![])).unwrap();
    db.apply_sync_batch(movements(false)).unwrap();
    assert!(db.account_link(depot).unwrap().backfill_due);
    db.apply_sync_batch(movements(true)).unwrap();
    assert!(!db.account_link(depot).unwrap().backfill_due);
}

// -- Size ------------------------------------------------------------------------------

/// What an update does once per account, and what importing the whole
/// history of one again costs, with 150,000 transactions stored. Run with
/// `cargo test --release -p kontofux-core completing_a_huge -- --ignored --nocapture`.
#[test]
#[ignore]
fn completing_a_huge_history_stays_quick() {
    use crate::test_support::{big_database, HUGE};
    use std::time::{Duration, Instant};

    let mut db = big_database(HUGE);
    mark_read_earlier(&mut db);
    let last_day = db.transactions.iter().map(|tx| tx.booking_date).max().unwrap();
    let mut run = |what: &str, from: Date, limit: Duration, change: fn(Transaction) -> Transaction| {
        let again: Vec<Transaction> = db
            .transactions
            .iter()
            .filter(|tx| tx.account_id == 1 && tx.booking_date >= from)
            .map(|tx| change(tx.clone()))
            .collect();
        let count = again.len();
        let held = db.clone();
        let started = Instant::now();
        let outcome = db.merge_transactions(1, again, None, crate::sync::Merge::Sync);
        let took = started.elapsed();
        eprintln!("{what}: {count} of {}: {took:?}, {outcome:?}", db.transactions.len());
        assert!(took < limit, "{what}: {took:?}");
        drop(held);
        outcome
    };
    let with_code = |tx: Transaction| Transaction { extras: said(keys::ISO_CODE, "PMNT/RCDT/ESCT"), ..tx };
    let with_bank = |tx: Transaction| Transaction { extras: said(keys::BANK_NAME, "Bank"), ..tx };
    let quarter = last_day.add_days(-89);
    run("nothing to learn", quarter, Duration::from_millis(250), |tx| tx);
    let learned = run("90 days with their code", quarter, Duration::from_millis(250), with_code);
    assert!(learned.inserted == 0 && learned.completed > 200, "{learned:?}");
    let learned = run("all of an account with the banks", Date::MIN, Duration::from_millis(1_000), with_bank);
    assert!(learned.inserted == 0 && learned.completed > 14_000, "{learned:?}");
    // Every entry new, and tried as what an earlier version read.
    let new = run("all of an account, unknown", Date::MIN, Duration::from_millis(1_500), |tx| Transaction {
        counterparty: format!("{} new", tx.counterparty),
        provenance: TransactionProvenance { bank_ref: None, ..tx.provenance },
        ..tx
    });
    assert!(new.inserted > 14_000, "{new:?}");
}
