/* sync/tests/earlier.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How strict recognising what an earlier version read differently is. That
//! it recognises real documents is tested where they are read
//! (`kontofux-banking-fints`, `tests/earlier_reading.rs`).

use super::*;
use crate::extras::keys;

const IBAN: &str = "DE02120300000000202051";

/// As an earlier version read an MT940 entry whose text stood behind the
/// IBAN: without either.
fn old() -> Transaction {
    Transaction { purpose: "Rent".into(), ..booked("Landlord", -65_000, day(12), None) }
}

/// The same entry as it is read now.
fn new() -> Transaction {
    Transaction { purpose: "Rent\nFlat 7".into(), counterparty_iban: Some(IBAN.into()), ..old() }
}

/// A database that an earlier version wrote, with what it synced.
fn written_earlier(entries: Vec<Transaction>) -> (Database, u64) {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, entries)).unwrap();
    mark_read_earlier(&mut db);
    (db, account)
}

/// Whether `entry` is taken for one of the stored bookings.
fn known(db: &mut Database, account: u64, entry: Transaction) -> bool {
    db.apply_sync_batch(batch(account, vec![entry])).unwrap().duplicates == 1
}

#[test]
fn a_booking_without_the_text_it_lost_is_the_same() {
    let (mut db, account) = written_earlier(vec![old()]);
    assert!(known(&mut db, account, new()));
    let [rent] = of_account(&db, account)[..] else { panic!() };
    assert_eq!((&*rent.purpose, rent.extras.text(keys::LEARNED_PURPOSE)), ("Rent", Some("Rent\nFlat 7")));
}

/// Whichever of two equal pieces was lost, it is clear which booking it is.
#[test]
fn a_text_of_equal_pieces_is_learned_too() {
    let (mut db, account) = written_earlier(vec![old()]);
    let entry = Transaction { purpose: "Rent\nRent".into(), ..new() };
    assert!(known(&mut db, account, entry));
    assert_eq!(of_account(&db, account)[0].extras.text(keys::LEARNED_PURPOSE), Some("Rent\nRent"));
}

/// Everything that differs in a way the earlier reading doesn't explain
/// makes it another booking.
#[test]
fn a_booking_that_differs_otherwise_is_another_one() {
    let with_iban = |tx: Transaction| Transaction { counterparty_iban: Some("DE89370400440532013000".into()), ..tx };
    let e2e = |tx: Transaction| Transaction { end_to_end_reference: Some("E-1".into()), ..tx };
    let reference = |tx: Transaction, bank_ref| Transaction { provenance: ref_provenance(bank_ref), ..tx };
    let no_iban = Transaction { counterparty_iban: None, ..new() };
    for (what, stored, entry) in [
        ("day", old(), Transaction { booking_date: day(13), ..new() }),
        ("amount", old(), Transaction { amount: eur(-65_001), ..new() }),
        ("counterparty", old(), Transaction { counterparty: "Other".into(), ..new() }),
        ("text", Transaction { purpose: "Deposit".into(), ..old() }, new()),
        ("more lost than there was room for", old(), Transaction { purpose: "Rent\nA\nB\nC".into(), ..new() }),
        ("nothing to lose a text behind", old(), no_iban),
        ("account", with_iban(old()), new()),
        ("end-to-end reference", e2e(old()), new()),
        ("end-to-end reference now", old(), e2e(new())),
        ("mandate", Transaction { creditor_id: Some("C".into()), mandate_reference: Some("M".into()), ..old() }, new()),
        ("purpose code", Transaction { purpose_code: Some("SALA".into()), ..old() }, new()),
        ("bank reference", reference(old(), "R1"), reference(new(), "R2")),
        ("status", old(), Transaction { status: BookingStatus::Pending, ..new() }),
        ("status then", Transaction { status: BookingStatus::Pending, booking_date: day(1), ..old() }, new()),
    ] {
        let (mut db, account) = written_earlier(vec![stored]);
        assert!(!known(&mut db, account, entry), "another {what}");
    }
}

/// Only what an earlier version stored counts: the same difference between
/// two bookings of today is a real one.
#[test]
fn a_booking_this_version_stored_is_never_taken_for_one_with_more_text() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![old()])).unwrap();
    assert!(!known(&mut db, account, new()), "an account without the note");

    let (mut db, account) = written_earlier(vec![booked("Shop", -1_000, day(11), None)]);
    db.apply_sync_batch(batch(account, vec![old()])).unwrap();
    assert!(!known(&mut db, account, new()), "a transaction after the note");
}

/// The bank lists the rent twice, with and without the text: the one it
/// was is taken, the other one is new.
#[test]
fn a_booking_is_taken_for_one_entry_only() {
    let (mut db, account) = written_earlier(vec![old()]);
    let summary = db.apply_sync_batch(batch(account, vec![new(), old()])).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates), (1, 1));
    let purposes: Vec<&str> = of_account(&db, account).iter().map(|tx| &*tx.purpose).collect();
    assert_eq!(purposes, ["Rent", "Rent\nFlat 7"]);
}

/// Two of a day that lost different texts: both known, neither learns, as
/// nobody can say which is which.
#[test]
fn bookings_only_the_lost_text_told_apart_stay_as_many() {
    let other = || Transaction { purpose: "Rent\nGarage".into(), ..new() };
    let (mut db, account) = written_earlier(vec![old(), old()]);
    let summary = db.apply_sync_batch(batch(account, vec![new(), other()])).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates, summary.completed), (0, 2, 0));

    let (mut db, account) = written_earlier(vec![old()]);
    let summary = db.apply_sync_batch(batch(account, vec![new(), other()])).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates), (1, 1));
}

/// The own account as another's counterparty needs the own IBAN or none.
#[test]
fn the_own_side_is_only_taken_for_the_counterparty_where_it_can_be() {
    let stored = |iban: Option<&str>| Transaction {
        counterparty: "Erika".into(),
        counterparty_iban: iban.map(Into::into),
        ..old()
    };
    let entry = || Transaction { counterparty: String::new(), ..old() };
    for (iban, expected) in [(None, true), (Some(IBAN), true), (Some("DE89370400440532013000"), false)] {
        let (mut db, account) = written_earlier(vec![stored(iban)]);
        let own = db.account_mut(account).unwrap();
        (own.owner, own.iban) = (Some("Erika".into()), Some("DE02 1203 0000 0000 2020 51".into()));
        assert_eq!(known(&mut db, account, entry()), expected, "{iban:?}");
    }
}

/// An edited pending entry, which the bank names otherwise when it books
/// it, isn't left behind.
#[test]
fn a_pending_entry_read_earlier_hands_over_to_its_booking() {
    let waiting = Transaction { status: BookingStatus::Pending, counterparty: "Erika".into(), ..old() };
    let (mut db, account) = written_earlier(vec![waiting]);
    db.account_mut(account).unwrap().owner = Some("Erika".into());
    let id = of_account(&db, account)[0].id;
    db.transaction_mut(id).unwrap().comment = Some("Mine".into());
    let booking = Transaction { counterparty: String::new(), ..old() };

    let summary = db.apply_sync_batch(batch(account, vec![booking])).unwrap();

    assert_eq!((summary.updated_pending, summary.kept_pending), (1, 0));
    let [rent] = of_account(&db, account)[..] else { panic!() };
    assert!(rent.status.is_booked());
    assert_eq!(rent.comment.as_deref(), Some("Mine"));
}

#[test]
fn the_note_is_the_highest_id_from_a_bank_or_a_file() {
    let (mut db, account) = setup();
    let other = db.add_account("Cash", "Wallet".into(), AccountType::Cash, eur(0));
    db.apply_sync_batch(batch(account, vec![old(), booked("Shop", -1_000, day(11), None)])).unwrap();
    db.add_transaction(account, booked("Manual", -1, day(1), None)).unwrap();
    db.add_transaction(other, booked("Manual", -1, day(1), None)).unwrap();
    // Moved away: still of the account it came into.
    let moved = find(&db, "Shop")[0].clone();
    db.update_transaction(moved.id, other, moved.clone()).unwrap();

    mark_read_earlier(&mut db);

    let note = |id| db.account(id).unwrap().extras.get(keys::READ_EARLIER_THROUGH);
    assert_eq!(note(account), Some(2));
    assert_eq!(note(other), None, "only manual entries of its own");
}
