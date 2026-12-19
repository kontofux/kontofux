/* sync/tests/switch.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The syncs of a link that took its account over from another source
//! (one source per account, `crate::bank_link::switch`): the earlier
//! source's days are left out, the overlap before the switch is matched
//! one to one, and each booking is there once or marked.

use super::*;
use crate::{SwitchStart, SOURCE_OVERLAP_DAYS};

/// The second source.
const SECOND: u64 = 2;

/// The account of `setup()`, synced through the 20th by its bank
/// (`CONNECTION`) with `earlier`, then switched to `SECOND`: its bookings
/// come from there from the 21st on.
fn switched(earlier: Vec<Transaction>) -> (Database, u64) {
    let (mut db, account) = setup();
    let mut first = batch(account, earlier);
    first.transactions.as_mut().unwrap().to = day(20);
    db.apply_sync_batch(first).unwrap();
    let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
    let second = db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    assert_eq!(second, SECOND);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, SECOND, &remote, SwitchStart::Continue).unwrap();
    assert_eq!(db.account_link(account).unwrap().source_start, Some(day(21)));
    (db, account)
}

/// A batch of the second source reporting `entries` for `from` to `to`.
fn second_batch(account_id: u64, from: Date, to: Date, entries: Vec<Transaction>) -> SyncBatch {
    let mut batch = batch(account_id, entries);
    batch.connection_id = SECOND;
    batch.fetched_on = to;
    batch.transactions.as_mut().unwrap().from = from;
    batch.transactions.as_mut().unwrap().to = to;
    batch
}

fn in_june(day: u32) -> Date {
    Date::new(2026, 6, day).unwrap()
}

fn marked(db: &Database, counterparty: &str) -> Vec<bool> {
    find(db, counterparty).iter().map(|tx| tx.extras.has(keys::POSSIBLE_DUPLICATE)).collect()
}

#[test]
fn the_earlier_source_s_days_are_left_out_and_counted() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);

    let entries = vec![
        booked("Long ago", -1, day(1), None),
        pending("Long ago pending", -2, day(10)),
        booked("After", -3, day(22), None),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(1), day(25), entries)).unwrap();

    assert_eq!((summary.left_out_before_source, summary.new_transactions), (2, 1));
    assert!(find(&db, "Long ago").is_empty() && find(&db, "Long ago pending").is_empty());
    assert_eq!(marked(&db, "After"), [false], "from the switch on, stored as usual");
    assert_eq!(find(&db, "Old").len(), 1, "the earlier source's history stays");
}

#[test]
fn bookings_both_sources_have_are_there_once() {
    let rent = Transaction {
        purpose: "Miete Mai Wohnung 3 links".into(),
        ..booked("Hausverwaltung", -80_000, day(12), Some("A1"))
    };
    let (mut db, account) = switched(vec![rent.clone(), booked("REWE Markt GmbH", -2_350, day(15), Some("A2"))]);

    // The same two bookings with the second source's texts and references:
    // the rent by its purpose (a cross-source key), the card payment by
    // amount and date alone, two days later.
    let entries = vec![
        Transaction {
            counterparty: "HAUSVERWALTUNG".into(),
            provenance: TransactionProvenance { bank_ref: Some("B1".into()), ..TransactionProvenance::default() },
            ..rent
        },
        booked("REWE SAGT DANKE", -2_350, day(17), Some("B2")),
        booked("Bakery", -420, day(23), Some("B3")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions, summary.possible_duplicates), (2, 1, 0));
    assert_eq!(of_account(&db, account).len(), 3);
    assert!(find(&db, "REWE SAGT DANKE").is_empty());
}

#[test]
fn an_overlap_booking_that_isn_t_one_to_one_is_kept_and_marked() {
    let (mut db, account) = switched(vec![
        booked("Shop A", -500, day(13), None),
        booked("Shop B", -500, day(15), None),
        booked("Kiosk", -700, day(13), None),
    ]);

    let entries = vec![
        // Two bookings it may be.
        booked("SHOP", -500, day(14), Some("B1")),
        // One booking two entries may be.
        booked("KIOSK 1", -700, day(13), Some("B2")),
        booked("KIOSK 2", -700, day(14), Some("B3")),
        // None of that amount, but bookings of the earlier source are near.
        booked("Unknown", -999, day(19), Some("B4")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(25), entries)).unwrap();

    assert_eq!((summary.new_transactions, summary.possible_duplicates, summary.duplicates), (4, 4, 0));
    for name in ["SHOP", "KIOSK 1", "KIOSK 2", "Unknown"] {
        assert_eq!(marked(&db, name), [true], "{name}");
    }
    assert_eq!(marked(&db, "Shop A"), [false], "the earlier source's stay as they are");
}

#[test]
fn the_overlap_starts_ten_days_before_the_switch_and_ends_before_it() {
    let (mut db, account) = switched(vec![
        booked("Early", -888, day(12), None),
        booked("Late", -999, day(20), None),
        booked("Edge", -777, day(9), None),
    ]);
    assert_eq!(db.account_link(account).unwrap().keeps_bookings_from(), Some(day(11)));
    assert_eq!(day(21).add_days(-SOURCE_OVERLAP_DAYS), day(11));

    let entries = vec![
        // Its first day: matched.
        booked("EARLY", -888, day(11), Some("B1")),
        // The day before: the earlier source's, even though one matches.
        booked("EDGE", -777, day(10), Some("B2")),
        // The switch day: stored as usual, even though one is near.
        booked("LATE", -999, day(21), Some("B3")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(10), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.left_out_before_source, summary.new_transactions), (1, 1, 1));
    assert!(find(&db, "EARLY").is_empty() && find(&db, "EDGE").is_empty());
    assert_eq!(marked(&db, "LATE"), [false]);
}

#[test]
fn the_overlap_ends_once_the_new_source_synced_ten_days_past_the_switch() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(11), day(30), Vec::new())).unwrap();
    assert!(db.account_link(account).unwrap().in_source_overlap(), "through the 30th: one day short");
    db.apply_sync_batch(second_batch(account, day(20), day(31), Vec::new())).unwrap();
    assert!(!db.account_link(account).unwrap().in_source_overlap());
    assert_eq!(db.account_link(account).unwrap().keeps_bookings_from(), Some(day(21)));

    // Older bookings asked for later stay the earlier source's.
    let entries = vec![booked("Back-dated", -5, day(15), None), booked("New", -6, in_june(2), None)];
    let summary = db.apply_sync_batch(second_batch(account, day(1), in_june(3), entries)).unwrap();

    assert_eq!((summary.left_out_before_source, summary.new_transactions, summary.possible_duplicates), (1, 1, 0));
    assert!(find(&db, "Back-dated").is_empty());
}

#[test]
fn only_booked_bookings_of_other_sources_count_in_the_overlap() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(18), None)]);
    let manual = Transaction { account_id: account, id: 900, ..booked("By hand", -300, day(15), None) };
    db.transactions.push(manual);
    db.apply_sync_batch(second_batch(account, day(11), day(21), vec![booked("Own", -400, day(14), Some("B1"))]))
        .unwrap();

    let entries = vec![
        // Like the entry made by hand, and like the second source's own.
        booked("BY HAND", -300, day(16), Some("B2")),
        booked("OWN AGAIN", -400, day(15), Some("B3")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(22), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.possible_duplicates), (0, 2));
    assert_eq!(marked(&db, "BY HAND"), [true]);
    assert_eq!(marked(&db, "OWN AGAIN"), [true]);
}

#[test]
fn a_booking_that_succeeds_the_earlier_source_s_pending_entry_is_no_duplicate() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), pending("Cafe", -420, day(19))]);
    let cafe = db.transactions.iter().position(|tx| tx.counterparty == "Cafe").unwrap();
    db.transactions.make_mut(cafe).comment = Some("with Erika".into());

    let entries = vec![booked("Cafe", -420, day(19), Some("B1")), pending("Kino", -1_200, day(20))];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(22), entries)).unwrap();

    assert_eq!((summary.updated_pending, summary.possible_duplicates), (1, 0));
    let booked_now = find(&db, "Cafe");
    assert_eq!(booked_now.len(), 1);
    assert!(booked_now[0].status.is_booked() && !booked_now[0].extras.has(keys::POSSIBLE_DUPLICATE));
    assert_eq!(booked_now[0].comment.as_deref(), Some("with Erika"), "the user's edit moved along");
    assert_eq!(marked(&db, "Kino"), [false], "pending entries are taken as usual");
}

#[test]
fn a_source_that_never_fetched_anything_leaves_no_duplicates() {
    let (mut db, account) = setup();
    let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
    db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, SECOND, &remote, SwitchStart::From(day(15))).unwrap();

    let entries = vec![
        booked("Before", -1, day(4), None),
        booked("Overlap", -2, day(6), None),
        booked("Then", -3, day(16), None),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(1), day(20), entries)).unwrap();

    assert_eq!((summary.left_out_before_source, summary.new_transactions, summary.possible_duplicates), (1, 2, 0));
    assert_eq!(marked(&db, "Overlap"), [false], "nothing it could be");
}

#[test]
fn switching_back_keeps_both_histories_each_booking_once() {
    let (mut db, account) = switched(vec![booked("Rent", -80_000, day(1), Some("A1"))]);
    let second_source =
        vec![booked("Card Shop", -1_500, day(24), Some("B1")), booked("Gym", -3_000, day(27), Some("B2"))];
    db.apply_sync_batch(second_batch(account, day(11), day(28), second_source)).unwrap();

    // Back to the bank, which goes on after the second source's last day.
    let remote = BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, CONNECTION, &remote, SwitchStart::Continue).unwrap();
    assert_eq!(db.account_link(account).unwrap().source_start, Some(day(29)));
    let mut back = batch(
        account,
        vec![
            // Its own earlier booking, the second source's two in its own
            // words, and a new one.
            booked("Rent", -80_000, day(1), Some("A1")),
            booked("KARTENZAHLUNG SHOP", -1_500, day(25), Some("A7")),
            booked("FITNESS", -3_000, day(26), Some("A8")),
            booked("Salary", 300_000, day(30), Some("A9")),
        ],
    );
    back.fetched_on = day(31);
    back.transactions = Some(SyncedTransactions { from: day(19), to: day(31), ..back.transactions.unwrap() });
    let summary = db.apply_sync_batch(back).unwrap();

    assert_eq!((summary.left_out_before_source, summary.duplicates, summary.new_transactions), (1, 2, 1));
    let counterparties: Vec<&str> = of_account(&db, account).iter().map(|tx| tx.counterparty.as_str()).collect();
    assert_eq!(counterparties, ["Rent", "Card Shop", "Gym", "Salary"]);
}

#[test]
fn the_earlier_source_s_pending_entries_before_the_overlap_stay_as_they_are() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), pending("Hotel", -9_000, day(8))]);

    // A batch from further back than asked: its days before the overlap
    // are left out, so they say nothing about pending entries then.
    db.apply_sync_batch(second_batch(account, day(1), day(22), vec![booked("New", -5, day(21), None)])).unwrap();

    let hotel = find(&db, "Hotel");
    assert_eq!(hotel.len(), 1);
    assert!(!hotel[0].status.is_booked());
}

#[test]
fn a_pending_entry_of_the_earlier_source_is_no_booking_to_match() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), pending("Kiosk", -300, day(15))]);

    // An incomplete answer replaces no pending entry: the earlier source's
    // stays, and the booking of the same amount is kept, not matched to it.
    let mut incomplete = second_batch(account, day(11), day(22), vec![booked("SHOP X", -300, day(16), Some("B1"))]);
    incomplete.transactions.as_mut().unwrap().complete = false;
    let summary = db.apply_sync_batch(incomplete).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (1, 0));
    assert_eq!(marked(&db, "SHOP X"), [true]);
    assert_eq!(find(&db, "Kiosk").len(), 1);
}

#[test]
fn a_booking_another_entry_is_already_is_no_booking_to_match() {
    let rent =
        Transaction { purpose: "Miete Mai Wohnung 3 links".into(), ..booked("Hausverwaltung", -80_000, day(12), None) };
    let (mut db, account) = switched(vec![rent.clone(), booked("Old", -100, day(18), None)]);

    // The rent again, by its purpose; and a second payment of that amount
    // two days later, which only the rent is near.
    let entries = vec![
        Transaction { provenance: TransactionProvenance { bank_ref: Some("B1".into()), ..Default::default() }, ..rent },
        booked("Deposit", -80_000, day(14), Some("B2")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(22), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions, summary.possible_duplicates), (1, 1, 1));
    assert_eq!(marked(&db, "Deposit"), [true]);
}
