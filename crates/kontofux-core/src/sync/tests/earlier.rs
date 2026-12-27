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
use crate::sync::earlier::{EarlierReading, Threads};
use crate::sync::recognise::{recognise, Bookings, Entry};
use crate::ImportFormat;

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
        ("purpose code now", Transaction { purpose_code: Some("RENT".into()), ..old() }, salary(new())),
        (
            "purpose code without an IBAN or BIC",
            old(),
            Transaction { counterparty_iban: None, counterparty_bic: None, ..salary(new()) },
        ),
        ("bank reference", reference(old(), "R1"), reference(new(), "R2")),
        ("status", old(), Transaction { status: BookingStatus::Pending, ..new() }),
        ("status then", Transaction { status: BookingStatus::Pending, booking_date: day(1), ..old() }, new()),
    ] {
        let (mut db, account) = written_earlier(vec![stored]);
        assert!(!known(&mut db, account, entry), "another {what}");
    }
}

/// A purpose code written right behind an IBAN or BIC
/// (`BIC+BYLADEM1001PURP+SALA Rent`) went with it and with the text behind.
fn salary(tx: Transaction) -> Transaction {
    Transaction { purpose_code: Some("SALA".into()), counterparty_bic: Some("BYLADEM1001".into()), ..tx }
}

#[test]
fn a_purpose_code_lost_with_the_text_behind_an_iban_is_the_same_booking() {
    let (mut db, account) = written_earlier(vec![Transaction { purpose: String::new(), ..old() }]);
    let entry = Transaction { purpose: "Rent".into(), ..salary(new()) };
    assert!(known(&mut db, account, entry));
    let [rent] = of_account(&db, account)[..] else { panic!() };
    assert_eq!(rent.purpose_code, None, "rules read what was stored");

    // Nothing else lost: the code alone.
    let (mut db, account) = written_earlier(vec![Transaction { purpose: String::new(), ..old() }]);
    assert!(known(&mut db, account, Transaction { purpose: String::new(), ..salary(new()) }));
}

const OTHER_IBAN: &str = "DE17123456780000000001";

/// Two dues of a club, as an earlier version read them: one's whole text
/// stood behind the IBAN, the other one's in front of it.
fn dues(purpose: &str, mandate: Option<&str>) -> Transaction {
    Transaction {
        purpose: purpose.into(),
        mandate_reference: mandate.map(Into::into),
        creditor_id: mandate.map(|_| "DE98ZZZ09999999999".into()),
        ..booked("Club", -2_000, day(12), None)
    }
}

/// The text of one is now that of the other as it was read then: what
/// isn't in the fingerprint tells them apart, so neither comes in twice
/// and neither learns the other's IBAN.
#[test]
fn equal_bookings_of_a_day_do_not_take_each_others_place() {
    let (mut db, account) = written_earlier(vec![dues("", None), dues("Dues", Some("M-1"))]);
    let first = Transaction { counterparty_iban: Some(OTHER_IBAN.into()), ..dues("Dues", None) };
    let second = Transaction { counterparty_iban: Some(IBAN.into()), ..dues("Dues\nTim", Some("M-1")) };

    let summary = db.apply_sync_batch(batch(account, vec![first, second])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
    let learned: Vec<(&str, Option<&str>)> =
        of_account(&db, account).iter().map(|tx| (&*tx.purpose, tx.extras.text(keys::LEARNED_IBAN))).collect();
    assert_eq!(learned, [("", Some(OTHER_IBAN)), ("Dues", Some(IBAN))]);
}

/// The same without a mandate: nothing but the lost text told them apart.
/// One entry has the other booking's text exactly, but the other entry may
/// be that booking too, so neither learns an IBAN or a purpose (MT940: one
/// `?20IBAN+X?21Dues`, the other `?20SVWZ+Dues?21IBAN+Y?22Tim?23BIC+…`).
#[test]
fn an_entry_with_another_bookings_text_learns_nothing_from_it() {
    for reversed in [false, true] {
        let (mut db, account) = written_earlier(vec![dues("", None), dues("Dues", None)]);
        let first = Transaction { counterparty_iban: Some(OTHER_IBAN.into()), ..dues("Dues", None) };
        let second = Transaction {
            counterparty_iban: Some(IBAN.into()),
            counterparty_bic: Some("BYLADEM1001".into()),
            ..dues("Dues\nTim", None)
        };
        let mut entries = vec![first, second];
        if reversed {
            entries.reverse();
        }

        let summary = db.apply_sync_batch(batch(account, entries)).unwrap();

        assert_eq!((summary.new_transactions, summary.duplicates, summary.completed), (0, 2, 0), "{reversed}");
        assert!(of_account(&db, account).iter().all(|tx| tx.extras.is_empty()), "{reversed}");
    }
}

/// Only one of them was stored: one entry is new, and the other one
/// learns nothing, as either may be the stored one.
#[test]
fn of_two_entries_that_may_be_one_booking_neither_learns() {
    let (mut db, account) = written_earlier(vec![dues("Dues", None)]);
    let first = Transaction { counterparty_iban: Some(OTHER_IBAN.into()), ..dues("Dues", None) };
    let second = Transaction { counterparty_iban: Some(IBAN.into()), ..dues("Dues\nTim", None) };

    let summary = db.apply_sync_batch(batch(account, vec![first, second])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates, summary.completed), (1, 1, 0));
    assert!(of_account(&db, account).iter().all(|tx| tx.extras.is_empty()));
}

/// camt: a booking that named only the own side, by its IBAN and without a
/// name. An earlier version took that IBAN for the counterparty's; with no
/// IBAN of the account to compare it with, the booking is still the same.
#[test]
fn the_own_side_of_an_account_without_an_iban_is_recognised_in_a_camt() {
    let camt = TransactionSource::FileImport(ImportFormat::Camt);
    let rebooking = |iban: Option<&str>| Transaction {
        counterparty: String::new(),
        counterparty_iban: iban.map(Into::into),
        purpose: "Rebooking".into(),
        provenance: TransactionProvenance { source: camt, ..TransactionProvenance::default() },
        ..booked("", 50_000, day(12), None)
    };
    let import = |db: &mut Database, account, tx| {
        let statement = ParsedStatement { transactions: vec![tx], ..ParsedStatement::default() };
        db.import_transactions(&statement, account, IMPORT_DAY, Timestamp(0))
    };
    let (mut db, account) = setup();
    assert_eq!(db.account(account).unwrap().iban, None);
    assert_eq!(import(&mut db, account, rebooking(Some(IBAN))).imported, 1);
    mark_read_earlier(&mut db);

    let summary = import(&mut db, account, rebooking(None));

    assert_eq!((summary.imported, summary.skipped_duplicates), (0, 1));
    // A bank's MT940 never named the own side so.
    let source = TransactionSource::FileImport(ImportFormat::Mt940);
    let mt940 = Transaction {
        provenance: TransactionProvenance { source, ..TransactionProvenance::default() },
        ..rebooking(None)
    };
    assert_eq!(import(&mut db, account, mt940).imported, 1);
}

/// camt: one of two rebookings named the own side, which is no
/// counterparty now; their end-to-end references tell which is which.
#[test]
fn equal_bookings_of_a_day_keep_their_own_references() {
    let rebooking = |name: &str, e2e: &str| Transaction {
        counterparty: name.into(),
        end_to_end_reference: Some(e2e.into()),
        ..dues("Rebooking", None)
    };
    let (mut db, account) = written_earlier(vec![rebooking("Erika", "E-1"), rebooking("", "E-2")]);
    db.account_mut(account).unwrap().owner = Some("Erika".into());

    let summary = db.apply_sync_batch(batch(account, vec![rebooking("", "E-1"), rebooking("", "E-2")])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
}

/// Of two bookings an entry may be, the one with its IBAN; the other one
/// is left for the entry that can be only that one.
#[test]
fn the_strongest_evidence_decides_which_booking_an_entry_is() {
    let stored = |iban: Option<&str>| Transaction { counterparty_iban: iban.map(Into::into), ..dues("", None) };
    let (mut db, account) = written_earlier(vec![stored(None), stored(Some(IBAN))]);
    let entry = |iban: &str| Transaction { counterparty_iban: Some(iban.into()), ..dues("Dues", None) };

    let summary = db.apply_sync_batch(batch(account, vec![entry(IBAN), entry(OTHER_IBAN)])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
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

/// Rents of `count` amounts as an earlier version read them, the entries
/// the bank reports of them now, and what each entry is: learned from (one
/// booking, one entry), known (two bookings, two entries of other texts),
/// taken for the only booking by whichever entry comes first (one booking,
/// two entries), new (no booking).
fn rents(count: i64) -> (Vec<Transaction>, Vec<Transaction>) {
    let rent = |n: i64, tx: Transaction| Transaction { amount: eur(-1_000 - n), ..tx };
    let garage = |n: i64| rent(n, Transaction { purpose: "Rent\nGarage".into(), ..new() });
    let (mut stored, mut entries) = (Vec::new(), Vec::new());
    for n in 0..count {
        let (bookings, reported) = match n % 4 {
            0 => (1, vec![rent(n, new())]),
            1 => (2, vec![rent(n, new()), garage(n)]),
            2 => (1, vec![rent(n, new()), garage(n)]),
            _ => (0, vec![rent(n, new())]),
        };
        stored.extend((0..bookings).map(|_| rent(n, old())));
        entries.extend(reported);
    }
    (stored, entries)
}

/// What each of `entries` is among the bookings of `account`, searched on
/// `threads`.
fn recognised_on(db: &Database, account: u64, entries: &[Transaction], threads: Threads) -> Vec<Entry> {
    let mut incoming = entries.to_vec();
    prepare(&mut incoming, account);
    let bookings = Bookings { stored: db.transactions.iter().enumerate().collect(), dismissed: Vec::new() };
    let earlier = EarlierReading::of(db.account(account).unwrap()).unwrap().on(threads);
    recognise(&bookings, &incoming, Some(&earlier)).entries
}

/// Many entries are searched on several threads: with the same result as
/// on one, also where the OS refuses some of the threads or all.
#[test]
fn many_entries_are_recognised_as_few_are() {
    let (stored, entries) = rents(400);
    let (db, account) = written_earlier(stored);

    let alone = recognised_on(&db, account, &entries, Threads::Exactly(1));

    let count = |what: fn(&Entry) -> bool| alone.iter().filter(|entry| what(entry)).count();
    let is = |entry: &Entry| matches!(entry, Entry::Is { text_lost: true, .. });
    assert_eq!((count(is), count(|e| *e == Entry::Known), count(|e| *e == Entry::New)), (100, 300, 200));
    for threads in [
        Threads::Exactly(4),
        Threads::Exactly(7),
        Threads::Refused { asked: 4, granted: 2 },
        Threads::Refused { asked: 3, granted: 0 },
    ] {
        assert_eq!(recognised_on(&db, account, &entries, threads), alone, "{threads:?}");
    }
    // Also few on several threads.
    let few = &entries[..20];
    assert_eq!(recognised_on(&db, account, few, Threads::Exactly(3)), &alone[..20]);
}

/// The stronger evidence for a booking decides before how many choices an
/// entry has: of two entries that may be the club's booking with the IBAN,
/// the one that assumes less lost text gets it, though the other one has no
/// other choice and so is new.
#[test]
fn evidence_decides_before_the_fewest_choices() {
    let with_iban = |tx: Transaction| Transaction {
        counterparty_iban: Some(IBAN.into()),
        counterparty_bic: Some("BYLADEM1001".into()),
        ..tx
    };
    let (mut db, account) = written_earlier(vec![with_iban(dues("Dues", None)), dues("Tom", None)]);
    // Only "Dues" is left of it with two pieces lost.
    let only_one_choice = with_iban(dues("Dues\nA\nB", None));
    // "Dues" with one piece lost, or "Tom" without an IBAN to agree on.
    let two_choices = with_iban(dues("Dues\nTom", None));

    let summary = db.apply_sync_batch(batch(account, vec![only_one_choice, two_choices])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (1, 1));
    assert_eq!(of_account(&db, account).last().map(|tx| &*tx.purpose), Some("Dues\nA\nB"));
}

/// Among entries with equal evidence, the one with the fewest choices gets
/// its only booking, whichever comes first, and the other one the booking
/// that is left.
#[test]
fn among_equals_the_entry_with_the_fewest_choices_comes_first() {
    let with_iban = |tx: Transaction| Transaction { counterparty_iban: Some(IBAN.into()), ..tx };
    let (mut db, account) = written_earlier(vec![dues("Dues", None), dues("Tom", None)]);
    // Its first choice is the only one of the other entry.
    let two_choices = with_iban(dues("Tom\nDues", None));
    let only_one_choice = with_iban(dues("Dues\nTim", None));

    let summary = db.apply_sync_batch(batch(account, vec![two_choices, only_one_choice])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
}

/// Of many entries, those of a day and amount no booking of an earlier
/// version has are not tried: where the user changed or deleted one, its
/// fingerprint's day and amount aren't known, so all are.
#[test]
fn many_entries_are_only_tried_on_the_days_and_amounts_of_earlier_bookings() {
    let (stored, entries) = rents(800);
    let (mut db, account) = written_earlier(stored);
    let days = |db: &Database, entries: usize| {
        let bookings = Bookings { stored: db.transactions.iter().enumerate().collect(), dismissed: Vec::new() };
        let earlier = EarlierReading::of(db.account(account).unwrap()).unwrap().on(Threads::Exactly(2));
        earlier.days(&bookings, entries).map(|days| days.len())
    };
    assert_eq!(days(&db, entries.len()), Some(600));
    assert_eq!(days(&db, 511), None, "few are tried anyway");

    // The user moved one to another day and amount: still found by its
    // fingerprint, as are all others.
    let first = of_account(&db, account)[0].id;
    let tx = db.transaction_mut(first).unwrap();
    (tx.booking_date, tx.amount) = (day(1), eur(-1));
    assert_eq!(days(&db, entries.len()), None);
    let entries = recognised_on(&db, account, &entries, Threads::Exactly(2));
    assert!(matches!(entries[0], Entry::Is { index: 0, text_lost: true }));

    // A deleted one keeps the day and amount it had then.
    let (stored, entries) = rents(800);
    let (mut db, account) = written_earlier(stored);
    let first = of_account(&db, account)[0].id;
    let tx = db.transaction_mut(first).unwrap();
    (tx.booking_date, tx.amount) = (day(1), eur(-1));
    assert!(db.remove_transaction(first).unwrap());
    let summary = db.apply_sync_batch(batch(account, entries.clone())).unwrap();
    assert_eq!(summary.new_transactions, 400, "the deleted one stays deleted");
}

/// Thousands of new MT940 entries of 14 pieces each ("Fetch Older", a file
/// of years) on an account of 15,000 bookings an earlier version wrote: the
/// days and amounts of those bookings rule out nearly all entries at once.
/// Where the user changed one of them, each entry is tried as what that
/// version may have read. Run with `cargo test --release -p kontofux-core
/// many_new_entries -- --ignored --nocapture`.
#[test]
#[ignore]
fn many_new_entries_are_tried_quickly() {
    use std::time::{Duration, Instant};

    let shop = |n: i64| booked("Shop", -1 - n, day(11), None);
    let (unchanged, account) = written_earlier((0..15_000).map(shop).collect());
    let mut changed = unchanged.clone();
    let first = of_account(&changed, account)[0].id;
    changed.transaction_mut(first).unwrap().purpose = "Mine".into();
    for (db, what, limits) in [(&unchanged, "unchanged", [100, 100, 150]), (&changed, "one changed", [400, 1_500, 800])]
    {
        for ((code, count), limit) in [(None, 5_000), (Some("SALA"), 5_000), (None, 10_000)].into_iter().zip(limits) {
            let purpose = |n: usize| (0..14).map(|i| format!("piece {i} of booking {n} text")).collect::<Vec<_>>();
            let entries: Vec<Transaction> = (0..count)
                .map(|n| Transaction {
                    purpose: purpose(n).join("\n"),
                    counterparty_iban: Some(IBAN.into()),
                    counterparty_bic: Some("BYLADEM1001".into()),
                    purpose_code: code.map(Into::into),
                    ..booked("Employer", -1 - n as i64, day(12), None)
                })
                .collect();
            let mut merged = db.clone();
            let started = Instant::now();
            let outcome = merged.merge_transactions(account, entries, None, crate::sync::Merge::Sync);
            let took = started.elapsed();
            eprintln!("{what}: {count} new, code {code:?}: {took:?}");
            assert_eq!(outcome.inserted, count);
            assert!(took < Duration::from_millis(limit), "{what}: {took:?}");
        }
    }
}
