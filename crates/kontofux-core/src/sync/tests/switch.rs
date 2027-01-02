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
use crate::{LeftOutEntry, SwitchLeftOut, SwitchStart, SOURCE_OVERLAP_DAYS};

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

/// A batch of `connection` reporting `entries` for the 1st to `to`.
fn batch_of(connection: u64, account_id: u64, to: Date, entries: Vec<Transaction>) -> SyncBatch {
    SyncBatch { connection_id: connection, ..second_batch(account_id, day(1), to, entries) }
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
    let said = SwitchLeftOut { first_day: day(11), known: 0, other: 2 };
    assert_eq!(summary.switch_left_out, Some(said), "the earlier source never had them");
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
    // the rent by its purpose (a cross-source key), the card payment by its
    // amount and the shop's name, two days later.
    let entries = vec![
        Transaction {
            counterparty: "HAUSVERWALTUNG".into(),
            provenance: TransactionProvenance { bank_ref: Some("B1".into()), ..TransactionProvenance::default() },
            ..rent
        },
        booked("KARTENZAHLUNG REWE MARKT 1234", -2_350, day(17), Some("B2")),
        booked("Bakery", -420, day(23), Some("B3")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions, summary.possible_duplicates), (2, 1, 0));
    assert_eq!(of_account(&db, account).len(), 3);
    assert!(find(&db, "KARTENZAHLUNG REWE MARKT 1234").is_empty());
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
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), entries)).unwrap();

    assert_eq!((summary.new_transactions, summary.possible_duplicates, summary.duplicates), (4, 4, 0));
    for name in ["SHOP", "KIOSK 1", "KIOSK 2", "Unknown"] {
        assert_eq!(marked(&db, name), [true], "{name}");
    }
    assert_eq!(marked(&db, "Shop A"), [false], "the earlier source's stay as they are");
}

#[test]
fn the_overlap_starts_ten_days_before_the_switch_and_reaches_past_it() {
    let (mut db, account) = switched(vec![
        booked("Early", -888, day(12), None),
        booked("Late", -999, day(20), None),
        booked("Edge", -777, day(9), None),
    ]);
    assert_eq!(db.keeps_bookings_from(db.account_link(account).unwrap()), Some(day(11)));
    assert_eq!(day(21).add_days(-SOURCE_OVERLAP_DAYS), day(11));

    let entries = vec![
        // Its first day: matched.
        booked("EARLY", -888, day(11), Some("B1")),
        // The day before: the earlier source's, even though one matches.
        booked("EDGE", -777, day(10), Some("B2")),
        // The switch day: the earlier source's last booking, a day later.
        booked("LATE", -999, day(21), Some("B3")),
        // After it, with nothing near: as usual.
        booked("AFTER", -999, day(24), Some("B4")),
    ];
    // From the 8th: the days around the matched booking are covered.
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.left_out_before_source, summary.new_transactions), (2, 1, 1));
    assert!(find(&db, "EARLY").is_empty() && find(&db, "EDGE").is_empty() && find(&db, "LATE").is_empty());
    assert_eq!(marked(&db, "AFTER"), [false]);
}

#[test]
fn the_overlap_ends_once_the_new_source_synced_ten_days_past_the_switch() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(11), day(30), Vec::new())).unwrap();
    assert!(db.in_source_overlap(db.account_link(account).unwrap()), "through the 30th: one day short");
    db.apply_sync_batch(second_batch(account, day(20), day(31), Vec::new())).unwrap();
    assert!(!db.in_source_overlap(db.account_link(account).unwrap()));
    assert_eq!(db.keeps_bookings_from(db.account_link(account).unwrap()), Some(day(21)));

    // Older bookings asked for later stay the earlier source's.
    let entries = vec![booked("Back-dated", -5, day(15), None), booked("New", -6, in_june(2), None)];
    let summary = db.apply_sync_batch(second_batch(account, day(1), in_june(3), entries)).unwrap();

    assert_eq!((summary.left_out_before_source, summary.new_transactions, summary.possible_duplicates), (1, 1, 0));
    assert!(find(&db, "Back-dated").is_empty());
    assert_eq!(summary.switch_left_out, None, "said on the first sync only");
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
        vec![booked("Card Shop", -1_500, day(24), Some("B1")), booked("Fitness Club", -3_000, day(27), Some("B2"))];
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
    // Its own earlier booking isn't one the earlier source has.
    assert_eq!(summary.switch_left_out, Some(SwitchLeftOut { first_day: day(19), known: 0, other: 1 }));
    let counterparties: Vec<&str> = of_account(&db, account).iter().map(|tx| tx.counterparty.as_str()).collect();
    assert_eq!(counterparties, ["Rent", "Card Shop", "Fitness Club", "Salary"]);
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

// -- Review fixes ---------------------------------------------------------------

/// Every booked entry of the batch may be the booking an overlap entry
/// would be matched to, also one left out before the overlap.
#[test]
fn an_entry_left_out_before_the_overlap_still_claims_its_booking() {
    let (mut db, account) = switched(vec![booked("Kiosk", -350, day(12), None), booked("Old", -100, day(18), None)]);

    // The earlier source's booking of the 12th comes as KIOSK A on the 10th
    // (left out); KIOSK B on the 13th is another payment of that amount.
    // One more of that amount on the 2nd, which no booking is near.
    let entries = vec![
        booked("KIOSK A", -350, day(10), Some("B1")),
        booked("KIOSK B", -350, day(13), Some("B2")),
        booked("KIOSK C", -350, day(2), Some("B3")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(1), day(25), entries)).unwrap();

    assert_eq!((summary.left_out_before_source, summary.new_transactions, summary.duplicates), (2, 1, 0));
    assert_eq!(marked(&db, "KIOSK B"), [true], "kept and marked, not matched");
    let said = SwitchLeftOut { first_day: day(11), known: 1, other: 1 };
    assert_eq!(summary.switch_left_out, Some(said), "the earlier source has one of them");
}

/// The same at the upper edge: entries from the first day on claim too.
#[test]
fn an_entry_after_the_switch_still_claims_its_booking() {
    let (mut db, account) = switched(vec![booked("Kiosk", -350, day(20), None)]);

    let entries = vec![booked("KIOSK X", -350, day(19), Some("B1")), booked("KIOSK Y", -350, day(22), Some("B2"))];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(25), entries)).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates, summary.possible_duplicates), (2, 0, 2));
    assert_eq!((marked(&db, "KIOSK X"), marked(&db, "KIOSK Y")), (vec![true], vec![true]));
}

/// A match needs the days around the booking reported completely: else an
/// entry not reported may be it.
#[test]
fn a_match_needs_the_days_around_the_booking_reported() {
    let (mut db, account) = switched(vec![booked("Shop", -700, day(12), None)]);

    let summary = db
        .apply_sync_batch(second_batch(account, day(11), day(25), vec![booked("SHOP", -700, day(11), Some("B1"))]))
        .unwrap();
    assert_eq!((summary.duplicates, summary.possible_duplicates), (0, 1), "the 9th and 10th weren't reported");

    let (mut db, account) = switched(vec![booked("Shop", -700, day(15), None)]);
    let mut incomplete = second_batch(account, day(1), day(25), vec![booked("SHOP", -700, day(14), Some("B1"))]);
    incomplete.transactions.as_mut().unwrap().complete = false;
    let summary = db.apply_sync_batch(incomplete).unwrap();
    assert_eq!((summary.duplicates, summary.possible_duplicates), (0, 1), "an incomplete report");
}

/// An entry matched to a booking of the earlier source that succeeds a
/// pending entry is that one's booking: kept, never dropped with it.
#[test]
fn a_matched_entry_that_succeeds_a_pending_entry_is_kept() {
    let (mut db, account) =
        switched(vec![booked("Hotel deposit", -9_000, day(16), None), pending("Hotel", -9_000, day(18))]);

    let entries = vec![booked("Hotel", -9_000, day(17), Some("B1"))];
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(25), entries)).unwrap();

    assert_eq!((summary.updated_pending, summary.duplicates, summary.removed_pending), (1, 0, 0));
    let hotel = find(&db, "Hotel");
    assert_eq!(hotel.len(), 1);
    assert!(hotel[0].status.is_booked() && !hotel[0].extras.has(keys::POSSIBLE_DUPLICATE));
    assert_eq!(find(&db, "Hotel deposit").len(), 1);
}

/// A matched entry that succeeds no pending entry is left out, also with
/// pending entries about.
#[test]
fn a_matched_entry_beside_a_pending_entry_it_doesn_t_succeed_is_left_out() {
    let (mut db, account) = switched(vec![booked("Shop", -700, day(15), None), pending("Cinema", -1_200, day(19))]);

    let entries = vec![booked("SHOP", -700, day(14), Some("B1")), booked("Cinema", -1_200, day(19), Some("B2"))];
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.updated_pending), (1, 1));
    assert!(find(&db, "SHOP").is_empty());
    assert_eq!(find(&db, "Cinema").len(), 1);
}

/// The earlier source's booking of the next business day: the switch goes
/// on after it, and the new source's copy of it is matched.
#[test]
fn a_booking_dated_after_the_last_fetched_day_is_matched_once() {
    let (mut db, account) = setup();
    let mut first = batch(account, vec![booked("Old", -100, day(12), None), booked("Rent", -80_000, day(21), None)]);
    first.transactions.as_mut().unwrap().to = day(20);
    db.apply_sync_batch(first).unwrap();
    let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
    db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, SECOND, &remote, SwitchStart::Continue).unwrap();
    assert_eq!(db.account_link(account).unwrap().source_start, Some(day(22)));

    let entries = vec![booked("RENT", -80_000, day(22), Some("B1")), booked("New", -5, day(24), Some("B2"))];
    let summary = db.apply_sync_batch(second_batch(account, day(12), day(28), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions, summary.possible_duplicates), (1, 1, 0));
    assert_eq!(marked(&db, "New"), [false], "after the switch with nothing near: as usual");
}

/// The new source's own pending entries from before the switch keep the
/// overlap open until their bookings came.
#[test]
fn the_new_source_s_pending_entries_before_the_switch_keep_the_overlap_open() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(11), day(25), vec![pending("Taxi", -2_500, day(19))])).unwrap();
    db.apply_sync_batch(second_batch(account, day(21), day(31), Vec::new())).unwrap();
    let link = |db: &Database| db.account_link(account).unwrap().clone();
    assert!(db.in_source_overlap(&link(&db)), "the taxi is still pending");
    assert_eq!(db.keeps_bookings_from(&link(&db)), Some(day(11)));

    let summary = db
        .apply_sync_batch(second_batch(account, day(11), in_june(2), vec![booked("Taxi", -2_500, day(19), Some("B1"))]))
        .unwrap();

    assert_eq!((summary.left_out_before_source, summary.updated_pending), (0, 1));
    assert!(find(&db, "Taxi")[0].status.is_booked());
    assert!(!db.in_source_overlap(&link(&db)), "resolved");
    assert_eq!(summary.switch_left_out, None, "said on the first sync only");
}

/// One the user changed stays when the bank drops it, and never gets a
/// booking: it doesn't keep the comparison going for good.
#[test]
fn a_pending_entry_that_is_never_booked_doesn_t_keep_the_overlap_open_for_good() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(5), day(25), vec![pending("Taxi", -2_500, day(19))])).unwrap();
    let taxi = db.transactions.iter().position(|tx| tx.counterparty == "Taxi").unwrap();
    db.transactions.make_mut(taxi).comment = Some("to the station".into());
    // The first day is the 21st: open until the 20th of June.
    for (to, open) in [(in_june(1), true), (in_june(19), true), (in_june(20), false)] {
        db.apply_sync_batch(second_batch(account, day(5), to, Vec::new())).unwrap();
        assert_eq!(db.in_source_overlap(db.account_link(account).unwrap()), open, "through {to}");
    }
    assert_eq!(find(&db, "Taxi").len(), 1, "the entry stays");
}

/// A booking of another source after the switch (a statement file): an
/// entry after the overlap may be it too.
#[test]
fn an_entry_after_the_overlap_still_claims_a_booking_near_it() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    let imported = Transaction {
        id: 900,
        account_id: account,
        provenance: TransactionProvenance {
            source: TransactionSource::FileImport(crate::ImportFormat::Camt),
            ..Default::default()
        },
        ..booked("Imported", -650, day(26), None)
    };
    db.transactions.push(imported);

    let entries =
        vec![booked("IMPORTED X", -650, day(24), Some("B1")), booked("IMPORTED Y", -650, day(28), Some("B2"))];
    let summary = db.apply_sync_batch(second_batch(account, day(11), day(31), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (0, 2));
    assert_eq!(marked(&db, "IMPORTED X"), [true]);
}

/// The batch must report the days after the booking too.
#[test]
fn a_match_needs_the_days_after_the_booking_reported() {
    let (mut db, account) = switched(vec![booked("Shop", -700, day(20), None)]);

    let summary = db
        .apply_sync_batch(second_batch(account, day(8), day(22), vec![booked("SHOP", -700, day(19), Some("B1"))]))
        .unwrap();

    assert_eq!((summary.duplicates, summary.possible_duplicates), (0, 1), "the 23rd wasn't reported");
}

// -- Re-check fixes -------------------------------------------------------------

/// The new source shows the earlier source's booking first as pending
/// (marked: until it is booked it is there twice), then booked: that is the
/// booking the account has, the pending entry goes, its user data moves to
/// the booking.
#[test]
fn the_new_source_s_pending_copy_of_a_booking_ends_in_that_booking() {
    let (mut db, account) = switched(vec![booked("Shop", -2_500, day(19), None), booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(8), day(25), vec![pending("Shop", -2_500, day(19))])).unwrap();
    let shops = find(&db, "Shop");
    assert_eq!(shops.len(), 2);
    let copy = shops.iter().find(|tx| !tx.status.is_booked()).unwrap();
    assert!(copy.extras.has(keys::POSSIBLE_DUPLICATE), "the transient duplicate is visible");
    let at = db.transactions.iter().position(|tx| tx.id == copy.id).unwrap();
    db.transactions.make_mut(at).comment = Some("gift".into());

    // Booked in the new source's words (the same text would be recognised
    // as the earlier source's booking right away).
    let booking = Transaction { purpose: "Kartenzahlung".into(), ..booked("Shop", -2_500, day(19), Some("B1")) };
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(26), vec![booking])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates, summary.possible_duplicates), (0, 1, 0));
    let shops = find(&db, "Shop");
    assert_eq!(shops.len(), 1, "once");
    assert!(
        shops[0].status.is_booked()
            && shops[0].provenance.source == TransactionSource::BankSync { connection_id: CONNECTION }
    );
    assert_eq!(shops[0].comment.as_deref(), Some("gift"), "the user's edit moved to the booking");
    assert!(!shops[0].extras.has(keys::POSSIBLE_DUPLICATE), "the only copy isn't marked by its pending one");
}

/// An unmarked pending entry that the next sync marks (bookings of another
/// source near it came meanwhile) is counted by that sync.
#[test]
fn a_pending_entry_marked_only_when_listed_again_is_counted_then() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    let first =
        db.apply_sync_batch(second_batch(account, day(8), day(25), vec![pending("Cafe", -420, day(22))])).unwrap();
    assert_eq!((first.possible_duplicates, marked(&db, "Cafe")), (0, vec![false]));
    for (id, on) in [(900, 21), (901, 23)] {
        db.transactions.push(Transaction {
            id,
            account_id: account,
            provenance: TransactionProvenance {
                source: TransactionSource::FileImport(crate::ImportFormat::Camt),
                ..Default::default()
            },
            ..booked("Imported", -420, day(on), None)
        });
    }

    let again =
        db.apply_sync_batch(second_batch(account, day(8), day(26), vec![pending("Cafe", -420, day(22))])).unwrap();

    assert_eq!(again.possible_duplicates, 1, "newly marked");
    assert_eq!(marked(&db, "Cafe"), [true]);
}

/// A marked pending entry listed again by the next sync stays marked but is
/// counted only by the sync that marked it.
#[test]
fn a_marked_pending_entry_listed_again_is_counted_once() {
    let (mut db, account) = switched(vec![booked("Shop", -2_500, day(19), None), booked("Old", -100, day(12), None)]);
    let first =
        db.apply_sync_batch(second_batch(account, day(8), day(25), vec![pending("Shop", -2_500, day(19))])).unwrap();
    assert_eq!(first.possible_duplicates, 1);

    let again =
        db.apply_sync_batch(second_batch(account, day(8), day(26), vec![pending("Shop", -2_500, day(19))])).unwrap();

    assert_eq!(again.possible_duplicates, 0, "named by the sync before");
    let copies: Vec<&Transaction> = find(&db, "Shop").into_iter().filter(|tx| !tx.status.is_booked()).collect();
    assert_eq!(copies.len(), 1);
    assert!(copies[0].extras.has(keys::POSSIBLE_DUPLICATE), "still marked");
}

/// The control: the new source's own pending entry with no booking of the
/// earlier source near it is booked as usual, unmarked.
#[test]
fn the_new_source_s_own_pending_entry_without_a_counterpart_is_booked_as_usual() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    db.apply_sync_batch(second_batch(account, day(8), day(25), vec![pending("Cafe", -420, day(22))])).unwrap();
    assert_eq!(marked(&db, "Cafe"), [false]);

    let summary = db
        .apply_sync_batch(second_batch(account, day(8), day(26), vec![booked("Cafe", -420, day(22), Some("B1"))]))
        .unwrap();

    assert_eq!((summary.updated_pending, summary.possible_duplicates), (1, 0));
    let cafe = find(&db, "Cafe");
    assert_eq!(cafe.len(), 1);
    assert!(cafe[0].status.is_booked() && !cafe[0].extras.has(keys::POSSIBLE_DUPLICATE));
}

/// A pending entry of the batch may be the earlier source's booking too: a
/// back-dated real booking of the same amount isn't matched and dropped.
#[test]
fn a_pending_entry_of_the_batch_claims_its_booking() {
    let (mut db, account) = switched(vec![booked("Kiosk", -700, day(15), None)]);

    let entries = vec![pending("KIOSK", -700, day(15)), booked("KIOSK NEW", -700, day(14), Some("B1"))];
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(25), entries)).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (0, 2));
    assert_eq!(marked(&db, "KIOSK NEW"), [true], "kept and marked");
    assert_eq!(marked(&db, "KIOSK"), [true]);
}

/// Switching back from a source that never completed a range but booked
/// beyond its first day: the overlap reaches past its latest booking.
#[test]
fn switching_back_from_an_always_incomplete_source_matches_its_late_bookings() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None)]);
    let mut incomplete =
        second_batch(account, day(11), day(29), vec![booked("Fitness Club", -3_000, day(28), Some("B1"))]);
    incomplete.transactions.as_mut().unwrap().complete = false;
    db.apply_sync_batch(incomplete).unwrap();
    let start = db.default_switch_start(account, day(31));
    assert_eq!(start, SwitchStart::From(day(21)));
    let remote = BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, CONNECTION, &remote, start).unwrap();

    let mut back = batch(account, vec![booked("FITNESS", -3_000, day(28), Some("A9"))]);
    back.fetched_on = day(31);
    back.transactions = Some(SyncedTransactions { from: day(11), to: day(31), ..back.transactions.unwrap() });
    let summary = db.apply_sync_batch(back).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));
    assert!(find(&db, "FITNESS").is_empty());
}

/// The booking of the new source's own marked pending entry stays marked
/// where it isn't sure either.
#[test]
fn the_booking_of_a_marked_pending_copy_stays_marked_when_unsure() {
    let (mut db, account) =
        switched(vec![booked("Shop", -2_500, day(17), None), booked("Shop", -2_500, day(20), None)]);
    db.apply_sync_batch(second_batch(account, day(8), day(25), vec![pending("Shop", -2_500, day(19))])).unwrap();

    let booking = Transaction { purpose: "Kartenzahlung".into(), ..booked("Shop", -2_500, day(19), Some("B1")) };
    let summary = db.apply_sync_batch(second_batch(account, day(8), day(26), vec![booking])).unwrap();

    assert_eq!(summary.updated_pending, 1);
    let new: Vec<&Transaction> = find(&db, "Shop").into_iter().filter(|tx| tx.purpose == "Kartenzahlung").collect();
    assert_eq!(new.len(), 1);
    assert!(new[0].extras.has(keys::POSSIBLE_DUPLICATE), "two bookings it may be");
}

// -- What an entry was taken for stays known ---------------------------------------

/// The account's only transaction of `minor`, and how many there are.
fn of_amount(db: &Database, minor: i64) -> Vec<&Transaction> {
    db.transactions.iter().filter(|tx| tx.amount == eur(minor)).collect()
}

/// An entry left out once is that booking in every later sync: also where
/// the days around it aren't read any more, where another payment of its
/// amount came meanwhile, and after the comparison with the earlier source.
#[test]
fn an_entry_left_out_once_never_comes_back() {
    for reference in [Some("B1"), None] {
        let (mut db, account) =
            switched(vec![booked("Old", -100, day(12), None), booked("Fitness Club", -3_000, day(20), None)]);
        let entry = Transaction {
            counterparty_bic: Some("BYLADEM1001".into()),
            ..booked("FITNESS", -3_000, day(21), reference)
        };
        let summary = db.apply_sync_batch(second_batch(account, day(5), day(24), vec![entry.clone()])).unwrap();
        assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));

        // At the edge of what is read.
        let edge = second_batch(account, day(21), day(25), vec![entry.clone()]);
        let summary = db.apply_sync_batch(edge).unwrap();
        assert_eq!((summary.duplicates, summary.new_transactions, summary.possible_duplicates), (1, 0, 0));
        // Beside another payment of that amount, which is new.
        let other = booked("ANOTHER GYM", -3_000, day(19), Some("B2"));
        let both = second_batch(account, day(5), day(31), vec![other.clone(), entry.clone()]);
        let summary = db.apply_sync_batch(both).unwrap();
        assert_eq!((summary.duplicates, summary.new_transactions), (1, 1));
        assert!(!db.in_source_overlap(db.account_link(account).unwrap()));
        // After the comparison, from the new source's first day on.
        let after = second_batch(account, day(21), in_june(1), vec![entry]);
        let summary = db.apply_sync_batch(after).unwrap();
        assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));

        let names: Vec<&str> = of_amount(&db, -3_000).iter().map(|tx| tx.counterparty.as_str()).collect();
        assert_eq!(names, ["Fitness Club", "ANOTHER GYM"], "{reference:?}");
        assert_eq!(of_amount(&db, -3_000)[0].counterparty_bic, None, "nothing of the entry's is added to it");
        assert_eq!(marked(&db, "Fitness Club"), [false]);
    }
}

/// What an entry must have in common with a booking to be left out: the same
/// day and no other name, or the same name days apart. Else it is kept and
/// marked, and stays so. What was left out is said once.
#[test]
fn an_entry_is_left_out_only_if_day_and_name_agree() {
    let named = |who: &str| Transaction { purpose: "PURCHASE".into(), ..booked(who, -700, day(15), None) };
    for (stored, who, on, matched) in [
        // Both named otherwise: another payment, also on the same day.
        ("Card Shop", "BAKERY", 15, false),
        ("Card Shop", "BAKERY", 16, false),
        ("REWE sagt Danke", "LIDL SAGT DANKE", 15, false),
        ("Card Shop", "KARTENZAHLUNG", 15, false),
        ("Card Shop", "SHOP 12 BERLIN", 15, true),
        ("Card Shop", "SHOP 12 BERLIN", 18, true),
        ("Card Shop", "SHOP 12 BERLIN", 19, false),
        // One without a name: the same day only.
        ("", "SHOP 12 BERLIN", 15, true),
        ("Card Shop", "", 15, true),
        ("", "SHOP 12 BERLIN", 16, false),
        ("", "", 16, false),
    ] {
        let case = format!("{stored:?} on the 15th, {who:?} on the {on}th");
        let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), named(stored)]);
        let mut entry = booked(who, -700, day(on), Some("B1"));
        entry.purpose = "PURCHASE".into();
        for (to, first) in [(24, true), (25, false)] {
            let sync = second_batch(account, day(5), day(to), vec![entry.clone()]);
            let summary = db.apply_sync_batch(sync).unwrap();
            let said = (summary.matched_elsewhere.count, summary.possible_duplicates, summary.new_transactions);
            let expected = if matched { (1, 0, 0) } else { (0, 1, 1) };
            assert_eq!(said, if first { expected } else { (0, 0, 0) }, "{case}");
            assert_eq!(of_amount(&db, -700).len(), if matched { 1 } else { 2 }, "{case}");
            let shown = LeftOutEntry { day: day(on), amount: eur(-700), counterparty: who.into() };
            assert_eq!(summary.matched_elsewhere.first, if first && matched { vec![shown] } else { vec![] }, "{case}");
        }
    }
}

/// The booking date of one is the value date of the other: near, but not
/// sure. A second one near makes a pair unsure too.
#[test]
fn a_value_date_marks_but_never_leaves_out() {
    let valued = |tx: Transaction, on| Transaction { value_date: Some(day(on)), ..tx };
    let shop = |on| booked("Card Shop", -700, day(on), None);
    let copy = |on| booked("CARD SHOP 12", -700, day(on), Some("B1"));
    for (stored, entry, marks) in [
        (valued(shop(12), 17), copy(17), 1),
        (shop(12), valued(copy(17), 12), 1),
        (valued(shop(12), 16), valued(copy(17), 13), 0),
    ] {
        let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), stored]);
        // From the first day on, where only a booking near it marks one.
        db.account_links[0].source_start = Some(day(17));
        let summary = db.apply_sync_batch(second_batch(account, day(1), day(25), vec![entry])).unwrap();
        assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, marks));
        assert_eq!(of_amount(&db, -700).len(), 2);
    }

    // The entry of the 20th may be the booking of the 14th, by its value
    // date: so that isn't surely the one of the 15th.
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), shop(14)]);
    let mut other = valued(copy(20), 14);
    other.provenance.bank_ref = Some("B2".into());
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), vec![copy(15), other])).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 2));

    // Within the three days it is as sure as without one.
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), valued(shop(14), 16)]);
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), vec![copy(16)])).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (1, 0));
}

/// An entry the bank sent that couldn't be read may be any booking's.
#[test]
fn a_batch_with_unreadable_entries_only_marks() {
    let (mut db, account) = switched(vec![booked("Card Shop", -700, day(15), None)]);
    let mut sync = second_batch(account, day(5), day(25), vec![booked("SHOP 12", -700, day(15), Some("B1"))]);
    sync.transactions.as_mut().unwrap().unreadable = true;
    let summary = db.apply_sync_batch(sync).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
    assert_eq!(db.account_link(account).unwrap().synced_through, Some(day(25)), "but it was read");
}

/// The new connection is removed and set up again: another one to
/// Kontofux, but it reports the same bookings.
#[test]
fn bookings_known_of_a_connection_are_known_after_it_was_set_up_again() {
    let earlier = vec![booked("Old", -100, day(12), None), booked("Card Shop", -700, day(15), Some("A1"))];
    let (mut db, account) = switched(earlier);
    let theirs = vec![booked("SHOP CARD", -700, day(16), Some("B1")), booked("Rent", -80_000, day(22), Some("B2"))];
    let first = second_batch(account, day(5), day(25), theirs.clone());
    assert_eq!(db.apply_sync_batch(first).unwrap().matched_elsewhere.count, 1);
    let kind = db.bank_connection(SECOND).unwrap().kind.clone();
    db.remove_bank_connection(SECOND).unwrap();
    let again = db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    assert_ne!(again, SECOND);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.link_bank_accounts(again, &[(remote, LinkDecision::Link(account))]).unwrap();

    let first = SyncBatch { connection_id: again, ..second_batch(account, day(1), day(26), theirs) };
    let summary = db.apply_sync_batch(first).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (2, 0));
    let left: Vec<&str> = of_account(&db, account).iter().map(|tx| tx.counterparty.as_str()).collect();
    assert_eq!(left, ["Old", "Card Shop", "Rent"]);
}

/// The same for one recognised by the counterparty, which counts only while
/// it is the only booking of its day and amount.
#[test]
fn an_entry_recognised_by_its_counterparty_stays_so_beside_a_second_one() {
    let iban = |tx: Transaction| Transaction { counterparty_iban: Some("DE89370400440532013000".into()), ..tx };
    let (mut db, account) = switched(vec![iban(booked("Landlord", -5_000, day(15), Some("A1")))]);
    let entry = Transaction { purpose: "Rent".into(), ..iban(booked("LANDLORD", -5_000, day(15), Some("B1"))) };
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), vec![entry.clone()])).unwrap();
    assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));

    // Listed late: a second payment to the same counterparty that day.
    let second = Transaction { purpose: "Heating".into(), ..iban(booked("LANDLORD", -5_000, day(15), Some("B2"))) };
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(26), vec![second, entry])).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (1, 1));
    let purposes: Vec<&str> = of_amount(&db, -5_000).iter().map(|tx| tx.purpose.as_str()).collect();
    assert_eq!(purposes, ["Landlord purpose", "Heating"]);
}

/// A new payment with the text or the counterparty of a booking another
/// entry is already isn't taken for it, also where a sync doesn't read
/// back to that entry.
#[test]
fn a_new_payment_is_never_taken_for_a_booking_another_entry_is() {
    let rent = |who: &str, on, reference| Transaction {
        purpose: "Miete Wohnung 3 links".into(),
        ..booked(who, -80_000, on, Some(reference))
    };
    let (mut db, account) = switched(vec![rent("Hausverwaltung", day(20), "A1")]);
    let summary = db
        .apply_sync_batch(second_batch(account, day(5), day(31), vec![rent("HAUSVERWALTUNG", day(18), "B1")]))
        .unwrap();
    assert_eq!((summary.duplicates, summary.new_transactions), (1, 0), "two days apart");

    for reads_from in [day(5), day(19)] {
        let mut db = db.clone();
        let mut entries = vec![rent("HAUSVERWALTUNG", day(18), "B1"), rent("HAUSVERWALTUNG", day(20), "B2")];
        entries.retain(|entry| entry.booking_date >= reads_from);
        let mut later = second_batch(account, reads_from, in_june(1), entries);
        // From the switch on, whatever its source_start.
        db.account_links[0].source_start = Some(reads_from);
        later.fetched_on = in_june(1);
        let summary = db.apply_sync_batch(later).unwrap();
        assert_eq!(summary.new_transactions, 1, "read from {reads_from}");
        assert_eq!(of_amount(&db, -80_000).len(), 2);
    }
}

/// The same where that entry is of the same day, but says less than the new
/// payment, whose text is the booking's.
#[test]
fn a_new_payment_of_the_same_day_and_text_is_new_too() {
    let text = "Miete Wohnung 3 links";
    let rent = Transaction { purpose: text.into(), ..booked("Hausverwaltung", -80_000, day(15), Some("A1")) };
    let (mut db, account) = switched(vec![rent]);
    let entry = booked("", -80_000, day(15), Some("B1"));
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), vec![entry.clone()])).unwrap();
    assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));

    let other = Transaction { purpose: text.into(), ..booked("Other landlord", -80_000, day(15), Some("B2")) };
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(26), vec![other, entry])).unwrap();

    assert_eq!((summary.duplicates, summary.new_transactions), (1, 1));
    assert_eq!(find(&db, "Other landlord").len(), 1);
}

/// What one connection calls a booking says nothing about other sources: a
/// file with its text and day is recognised as before.
#[test]
fn a_booking_a_connection_dates_otherwise_is_still_recognised_in_a_file() {
    let text = "Miete Wohnung 3 links";
    let rent = Transaction { purpose: text.into(), ..booked("Hausverwaltung", -80_000, day(15), Some("A1")) };
    let (mut db, account) = switched(vec![rent.clone()]);
    let entry = booked("HAUSVERWALTUNG", -80_000, day(17), Some("B1"));
    db.apply_sync_batch(second_batch(account, day(5), day(25), vec![entry])).unwrap();
    let source = TransactionSource::FileImport(crate::ImportFormat::Camt);
    let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
    let transactions = vec![Transaction { counterparty: "HAUSVERW.".into(), provenance, ..rent }];

    let file = ParsedStatement { transactions, ..ParsedStatement::default() };
    let summary = db.import_transactions(&file, account, IMPORT_DAY, Timestamp(0));

    assert_eq!((summary.imported, summary.skipped_duplicates), (0, 1));
}

/// The user deletes the earlier source's booking: the new source's copy of
/// it, left out before, stays away too; allowed again, it comes.
#[test]
fn the_copy_of_a_deleted_booking_stays_away_too() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(12), None), booked("Shop", -700, day(15), None)]);
    let sync = |db: &mut Database, to| {
        let entries = vec![booked("SHOP", -700, day(16), Some("B1"))];
        db.apply_sync_batch(second_batch(account, day(5), to, entries)).unwrap()
    };
    assert_eq!(sync(&mut db, day(24)).duplicates, 1);
    let shop = find(&db, "Shop")[0].id;
    db.remove_transaction(shop).unwrap();
    assert_eq!(db.dismissed_booking_counts().get(&account), Some(&1));

    let summary = sync(&mut db, day(25));

    assert_eq!((summary.duplicates, summary.new_transactions), (1, 0));
    assert!(of_amount(&db, -700).is_empty());
    db.forget_dismissed_bookings(account);
    assert_eq!(sync(&mut db, day(26)).new_transactions, 1);
}

/// A booking matched with one a file import brought in stands for the
/// bank's from then on, as one recognised by its texts does: the new source
/// won't bring it again, so removing the import must keep it.
#[test]
fn removing_an_import_keeps_what_the_new_source_reported() {
    use crate::import::DuplicateDecisions;
    use crate::{ImportFormat, ImportPart, ImportRecord};
    let (mut db, account) = setup();
    let mut first = batch(account, vec![booked("Old", -100, day(12), None)]);
    first.transactions.as_mut().unwrap().to = day(20);
    db.apply_sync_batch(first).unwrap();
    let from_file = |tx: Transaction| {
        let source = TransactionSource::FileImport(ImportFormat::Csv);
        Transaction { provenance: TransactionProvenance { source, ..TransactionProvenance::default() }, ..tx }
    };
    let rent = Transaction { purpose: "Miete Wohnung 3 links".into(), ..booked("Landlord", -80_000, day(14), None) };
    let entries = vec![
        from_file(booked("Card Shop", -700, day(15), None)),
        from_file(rent.clone()),
        from_file(booked("Only in the file", -900, day(16), None)),
    ];
    let file = ParsedStatement { transactions: entries, ..ParsedStatement::default() };
    let record = ImportRecord { file_name: "bookings.csv".into(), format: ImportFormat::Csv, profile: None };
    let part = ImportPart { position: 0, statement: &file, account_id: account };
    let import = db.import_file(&record, &[part], &DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0));
    let import = import.batch.unwrap();
    let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
    db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.switch_account_source(account, SECOND, &remote, SwitchStart::Continue).unwrap();
    let theirs = vec![
        booked("SHOP CARD PAYMENT", -700, day(16), Some("B1")),
        Transaction { counterparty: "LANDLORD".into(), ..rent },
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), theirs)).unwrap();
    assert_eq!((summary.duplicates, summary.new_transactions), (2, 0));

    let removal = db.remove_import(import).unwrap().unwrap();

    assert_eq!((removal.reported_by_bank.len(), removal.removed.len()), (2, 1));
    let left: Vec<&str> = of_account(&db, account).iter().map(|tx| tx.counterparty.as_str()).collect();
    assert_eq!(left, ["Old", "Card Shop", "Landlord"]);
}

/// The user keeps the file's copy of a booking and deletes the bank's: no
/// sync brings that one again, so removing the import must keep the file's.
#[test]
fn removing_an_import_keeps_a_booking_whose_bank_copy_was_deleted() {
    use crate::import::DuplicateDecisions;
    use crate::{ImportFormat, ImportPart, ImportRecord};
    for switches in [true, false] {
        let (mut db, account) = setup();
        let mut first = batch(account, vec![booked("Old", -100, day(12), None)]);
        first.transactions.as_mut().unwrap().to = day(20);
        db.apply_sync_batch(first).unwrap();
        let from_file = |name: &str, minor, on| {
            let source = TransactionSource::FileImport(ImportFormat::Csv);
            Transaction {
                provenance: TransactionProvenance { source, ..TransactionProvenance::default() },
                ..booked(name, minor, on, None)
            }
        };
        let entries = vec![
            from_file("Card Shop", -700, day(15)),
            from_file("Same amount, weeks before", -700, day(3)),
            from_file("Other amount", -701, day(19)),
        ];
        let file = ParsedStatement { transactions: entries, ..ParsedStatement::default() };
        let record = ImportRecord { file_name: "bookings.csv".into(), format: ImportFormat::Csv, profile: None };
        let part = ImportPart { position: 0, statement: &file, account_id: account };
        let import = db.import_file(&record, &[part], &DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0));
        let import = import.batch.unwrap();
        if switches {
            let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
            db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
            let remote =
                BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
            db.switch_account_source(account, SECOND, &remote, SwitchStart::Continue).unwrap();
        }
        let sync = |db: &mut Database, to| {
            let copy = booked("KARTENZAHLUNG", -700, day(18), Some("B1"));
            let mut sync = second_batch(account, day(5), to, vec![copy]);
            sync.connection_id = if switches { SECOND } else { CONNECTION };
            db.apply_sync_batch(sync).unwrap();
        };
        sync(&mut db, day(20));
        let copy = find(&db, "KARTENZAHLUNG")[0].id;
        db.remove_transaction(copy).unwrap();
        sync(&mut db, day(21));

        let removal = db.remove_import(import).unwrap().unwrap();

        assert_eq!((removal.bank_copy_deleted.len(), removal.removed.len()), (1, 2), "switches: {switches}");
        let left: Vec<&str> = of_account(&db, account).iter().map(|tx| tx.counterparty.as_str()).collect();
        assert_eq!(left, ["Old", "Card Shop"], "switches: {switches}");
        assert!(db.import_batch(import).is_some(), "it still names its import");
    }
}

/// The days before the overlap that are read only to compare are no news;
/// more of them, or none at all, are said as ever.
#[test]
fn days_read_only_to_compare_are_left_out_without_a_word() {
    let earlier = vec![booked("Old", -100, day(9), None), booked("Older", -200, day(12), None)];
    let mut entries = vec![booked("OLD", -100, day(9), Some("B1")), booked("OLDER", -200, day(11), Some("B2"))];
    let link = |db: &Database, account| db.account_link(account).unwrap().clone();
    let (mut db, account) = switched(earlier.clone());
    assert_eq!(db.reads_bookings_from(&link(&db, account)), Some(day(5)));

    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), entries.clone())).unwrap();

    assert_eq!((summary.left_out_before_source, summary.switch_left_out, summary.duplicates), (1, None, 1));
    entries.push(booked("EVEN OLDER", -300, day(4), Some("B3")));
    let (mut db, account) = switched(earlier);
    let summary = db.apply_sync_batch(second_batch(account, day(4), day(25), entries)).unwrap();
    assert_eq!(summary.switch_left_out, Some(SwitchLeftOut { first_day: day(11), known: 1, other: 1 }));
    db.apply_sync_batch(second_batch(account, day(5), day(31), Vec::new())).unwrap();
    assert_eq!(db.reads_bookings_from(&link(&db, account)), Some(day(21)), "after the overlap: its first day");
}

// -- A statement file first ---------------------------------------------------------

/// `tx` as a file of `format` brought it into `account`.
fn in_file(account_id: u64, id: u64, format: crate::ImportFormat, tx: Transaction) -> Transaction {
    let source = TransactionSource::FileImport(format);
    let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
    let mut tx = Transaction { id, account_id, provenance, ..tx };
    tx.provenance.origin_account_id = Some(account_id);
    let occurrence = 0;
    tx.provenance.fingerprint = Some(TransactionFingerprint { key: tx.fingerprint_key(), occurrence });
    tx
}

/// Without a switch, the bookings of files and of earlier connections are
/// compared, and nothing is left out for one of the latter; not what the user
/// entered or what is only announced.
#[test]
fn an_ordinary_sync_compares_with_bookings_from_files_and_earlier_connections() {
    let csv = crate::ImportFormat::Csv;
    for (from_file, expected) in [(true, (1, 1, 2)), (false, (0, 1, 3))] {
        let (mut db, account) = setup();
        let earlier = TransactionSource::BankSync { connection_id: 9 };
        let mut elsewhere = in_file(account, 901, csv, booked("Bakery", -350, day(15), None));
        elsewhere.provenance.source = earlier;
        db.transactions.push(elsewhere);
        db.transactions.push(Transaction { id: 902, account_id: account, ..booked("By hand", -300, day(15), None) });
        if from_file {
            db.transactions.push(in_file(account, 903, csv, booked("Card Shop", -700, day(15), None)));
        } else {
            // Announced in a file: no booking.
            db.transactions.push(in_file(account, 903, csv, pending("Card Shop", -700, day(5))));
        }
        // Announced in a file, before the days read: no booking either.
        db.transactions.push(in_file(account, 904, csv, pending("Taxi", -450, day(8))));
        let entries = vec![
            booked("BAKERY 12", -350, day(16), Some("B1")),
            booked("SHOP CARD", -700, day(16), None),
            booked("Cinema", -450, day(10), Some("B2")),
        ];
        let sync = SyncBatch { connection_id: CONNECTION, ..second_batch(account, day(10), day(25), entries) };

        let summary = db.apply_sync_batch(sync).unwrap();

        let did = (summary.matched_elsewhere.count, summary.possible_duplicates, summary.new_transactions);
        assert_eq!(did, expected, "from a file: {from_file}");
        assert_eq!(marked(&db, "BAKERY 12"), [true]);
        let noted = |tx: &Transaction| tx.extras.text(keys::ALSO_REPORTED_AS).is_some();
        assert_eq!(db.transactions.iter().filter(|tx| noted(tx)).count(), usize::from(from_file));
    }
}

/// The bank is set up again through another service, which has other texts:
/// nothing stored proves that it is the same account, so what may be there
/// twice is marked, however well it fits. What is recognised stays away, and
/// what has nothing near it is new.
#[test]
fn bookings_of_a_removed_connection_mark_those_of_the_next_one() {
    let rent = Transaction { purpose: "Miete Mai Wohnung 3 links".into(), ..booked("Landlord", -80_000, day(4), None) };
    let (mut db, account) = setup();
    let first = vec![
        booked("Card Shop", -700, day(12), Some("A1")),
        booked("Bakery", -290, day(14), Some("A2")),
        booked("Bakery", -290, day(15), Some("A3")),
        rent.clone(),
    ];
    db.apply_sync_batch(batch_of(CONNECTION, account, day(20), first)).unwrap();
    let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
    db.remove_bank_connection(CONNECTION).unwrap();
    let again = db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
    assert_ne!(again, CONNECTION);
    let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
    db.link_bank_accounts(again, &[(remote, LinkDecision::Link(account))]).unwrap();
    let theirs = vec![
        booked("CARD SHOP 12", -700, day(12), Some("B1")),
        booked("BAKERY 12", -290, day(14), Some("B2")),
        booked("BAKERY 12", -290, day(15), Some("B3")),
        Transaction { counterparty: "LANDLORD".into(), ..rent },
        booked("CINEMA", -900, day(16), Some("B4")),
        pending("CARD SHOP 2", -700, day(14)),
    ];

    let summary = db.apply_sync_batch(batch_of(again, account, day(21), theirs.clone())).unwrap();

    assert_eq!((summary.matched_elsewhere.count, summary.duplicates, summary.new_transactions), (0, 1, 5));
    assert_eq!(summary.possible_duplicates, 4);
    assert_eq!(marked(&db, "CARD SHOP 12"), [true]);
    assert_eq!(marked(&db, "BAKERY 12"), [true, true]);
    assert_eq!(marked(&db, "CARD SHOP 2"), [true]);
    assert_eq!((marked(&db, "CINEMA"), marked(&db, "Card Shop")), (vec![false], vec![false]));
    let stored = of_account(&db, account).len();
    let summary = db.apply_sync_batch(batch_of(again, account, day(22), theirs)).unwrap();
    assert_eq!((summary.new_transactions, summary.possible_duplicates), (0, 0));
    assert_eq!(of_account(&db, account).len(), stored);
}

/// What the connection itself brought is never compared: a payment of the same
/// amount the next day is new, also where the earlier one isn't read again.
#[test]
fn a_connection_s_own_bookings_mark_nothing() {
    for earlier in [None, Some(booked("Cinema", -900, day(3), None))] {
        let (mut db, account) = setup();
        if let Some(earlier) = earlier {
            let mut earlier = in_file(account, 901, crate::ImportFormat::Csv, earlier);
            earlier.provenance.source = TransactionSource::BankSync { connection_id: 9 };
            db.transactions.push(earlier);
        }
        let first = vec![booked("Bakery", -290, day(15), Some("B1"))];
        db.apply_sync_batch(batch_of(CONNECTION, account, day(15), first)).unwrap();
        let next = second_batch(account, day(16), day(17), vec![booked("Bakery", -290, day(16), Some("B2"))]);
        let summary = db.apply_sync_batch(SyncBatch { connection_id: CONNECTION, ..next }).unwrap();
        assert_eq!((summary.new_transactions, summary.possible_duplicates), (1, 0));
    }
}

/// A file's booking is no longer the only one an entry may be beside an
/// earlier connection's.
#[test]
fn beside_an_earlier_connection_s_booking_that_of_a_file_only_marks() {
    let (mut db, account) = setup();
    db.transactions.push(in_file(account, 901, crate::ImportFormat::Csv, booked("Card Shop", -700, day(15), None)));
    let mut elsewhere = in_file(account, 902, crate::ImportFormat::Csv, booked("Card Shop", -700, day(15), None));
    elsewhere.provenance.source = TransactionSource::BankSync { connection_id: 9 };
    db.transactions.push(elsewhere);
    let entries = vec![booked("CARD SHOP 12", -700, day(15), Some("B1"))];
    let summary = db.apply_sync_batch(batch_of(CONNECTION, account, day(25), entries)).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
}

/// Bookings the user moved into an account from another one may be what its
/// bank sends: the file was imported into the wrong account, say. They stay,
/// and so does the bank's, marked, whatever the two have in common: the other
/// account may have had one of its own.
#[test]
fn bookings_moved_into_an_account_mark_their_copies() {
    let source = |source| (source, booked("Card Shop", -700, day(15), Some("A1")));
    for (source, moved) in [
        source(TransactionSource::FileImport(crate::ImportFormat::Csv)),
        source(TransactionSource::BankSync { connection_id: CONNECTION }),
        source(TransactionSource::BankSync { connection_id: 9 }),
    ] {
        for switches in [false, true] {
            let (mut db, account) = if switches { switched(Vec::new()) } else { setup() };
            let connection = if switches { SECOND } else { CONNECTION };
            let other = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
            let mut moved = in_file(other, 901, crate::ImportFormat::Csv, moved.clone());
            moved.provenance.source = source;
            moved.account_id = account;
            db.transactions.push(moved.clone());
            let entries = || {
                let copy = booked("CARD SHOP 12", -700, day(15), Some("B1"));
                vec![copy, booked("Cinema", -900, day(15), Some("B2")), booked("Taxi", -700, day(22), Some("B3"))]
            };

            let summary = db.apply_sync_batch(batch_of(connection, account, day(25), entries())).unwrap();

            let case = format!("{source:?}, switches: {switches}");
            assert_eq!((summary.new_transactions, summary.matched_elsewhere.count), (3, 0), "{case}");
            assert_eq!(summary.possible_duplicates, 1, "{case}");
            assert_eq!(marked(&db, "CARD SHOP 12"), [true], "{case}");
            assert_eq!(db.transaction(901), Some(&moved), "{case}: nothing is noted on it");
            // Looked at, it isn't marked again.
            let copy = find(&db, "CARD SHOP 12")[0].id;
            let position = db.transactions.iter().position(|tx| tx.id == copy).unwrap();
            db.transactions.make_mut(position).extras = BankExtras::default();
            let summary = db.apply_sync_batch(batch_of(connection, account, day(26), entries())).unwrap();
            assert_eq!((summary.new_transactions, summary.possible_duplicates), (0, 0), "{case}");
            assert_eq!(marked(&db, "CARD SHOP 12"), [false], "{case}");
        }
    }
}

/// Once all the earlier source's bookings near the overlap are recognised, or
/// it has none there, what nothing is near is new.
#[test]
fn an_unknown_entry_is_new_if_the_earlier_source_has_nothing_near_the_overlap() {
    for (on, marks) in [(7, false), (8, true)] {
        let (mut db, account) = switched(vec![booked("Old", -100, day(on), None)]);
        db.apply_sync_batch(second_batch(account, day(5), day(25), vec![booked("Unknown", -999, day(15), None)]))
            .unwrap();
        assert_eq!(marked(&db, "Unknown"), [marks], "the {on}th");
    }
}

/// A duplicate the account has of the earlier source's booking stands for no
/// payment of the new one, also if it isn't marked (any more).
#[test]
fn a_duplicate_of_an_earlier_source_s_booking_stands_for_no_payment() {
    for marked in [false, true] {
        let (mut db, account) = switched(vec![booked("Baker", -290, day(14), None)]);
        let filed = Transaction { purpose: "Girocard".into(), ..booked("Baker", -290, day(15), None) };
        db.import_transactions(&file_statement(vec![filed]), account, IMPORT_DAY, crate::Timestamp(0));
        let duplicate = db.transactions.iter().find(|tx| tx.purpose == "Girocard").unwrap().id;
        if !marked {
            db.set_transactions_reviewed(&[duplicate].into(), true);
        }
        let entries =
            vec![booked("BAKER 12", -290, day(14), Some("B1")), booked("BAKER 12", -290, day(17), Some("B2"))];
        let sync = || second_batch(account, day(5), day(25), entries.clone());
        let summary = db.apply_sync_batch(sync()).unwrap();
        assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 2), "{marked}");
        db.remove_transaction(duplicate).unwrap();
        db.apply_sync_batch(sync()).unwrap();
        assert_eq!(find(&db, "BAKER 12").len(), 2, "{marked}");
    }
}

/// The earlier source booked a collective transfer as one, the new one books
/// each payment (see `super::batches`).
#[test]
fn the_payments_of_an_earlier_source_s_total_are_marked() {
    let (mut db, account) = switched(vec![booked("Old", -300, day(15), None)]);
    let part = |name, amount, index| booked(name, amount, day(16), Some(&format!("B#{index}")));
    let parts = vec![part("Rent", -200, 0), part("Power", -100, 1)];
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(25), parts)).unwrap();
    assert_eq!((summary.new_transactions, summary.possible_duplicates), (2, 2));
}

/// One the user entered by hand, one only announced, and one moved on into a
/// third account aren't compared; and one moved in is, beside a file's.
#[test]
fn only_booked_ones_from_a_bank_or_file_count_where_they_were_moved_to() {
    let csv = crate::ImportFormat::Csv;
    let (mut db, account) = setup();
    let other = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    let moved = |id, tx: Transaction, to| Transaction { account_id: to, ..in_file(other, id, csv, tx) };
    let mut by_hand = moved(901, booked("By hand", -701, day(15), None), account);
    by_hand.provenance.source = TransactionSource::Manual;
    db.transactions.push(by_hand);
    db.transactions.push(moved(902, pending("Announced", -702, day(3)), account));
    db.transactions.push(moved(903, booked("Elsewhere", -703, day(15), None), other));
    db.transactions.push(moved(904, booked("Card Shop", -704, day(15), None), account));
    db.transactions.push(in_file(account, 905, csv, booked("Card Shop", -704, day(15), None)));
    let entries = (1..=4).map(|n| booked(&format!("Shop {n}"), -700 - n, day(15), None)).collect();
    let summary = db.apply_sync_batch(batch_of(CONNECTION, account, day(25), entries)).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
    assert_eq!(marked(&db, "Shop 4"), [true]);
}

/// After a switch the earlier connection's bookings were compared for the days
/// both may have; later ones are new.
#[test]
fn after_the_overlap_of_a_switch_the_earlier_source_is_compared_no_more() {
    let (mut db, account) = switched(vec![booked("Kiosk", -350, day(20), None)]);
    db.apply_sync_batch(second_batch(account, day(5), day(31), Vec::new())).unwrap();
    assert!(!db.in_source_overlap(db.account_link(account).unwrap()));
    let entries = vec![booked("KIOSK", -350, day(22), Some("B1"))];
    let summary = db.apply_sync_batch(second_batch(account, day(5), in_june(2), entries)).unwrap();
    assert_eq!((summary.new_transactions, summary.possible_duplicates), (1, 0));
}

/// The days after a switch have their own rule, also with files about: an
/// entry from before it that nothing is near is marked, as the earlier
/// source kept those days. Afterwards files are compared.
#[test]
fn the_rule_of_a_switch_wins_over_that_of_files() {
    let (mut db, account) = switched(vec![booked("Old", -100, day(18), None)]);
    let csv = crate::ImportFormat::Csv;
    db.transactions.push(in_file(account, 900, csv, booked("Card Shop", -700, day(25), None)));
    let entries = vec![booked("Unknown", -999, day(19), Some("B1")), booked("SHOP CARD", -700, day(26), Some("B2"))];
    let summary = db.apply_sync_batch(second_batch(account, day(5), day(30), entries)).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (1, 1));
    assert_eq!(marked(&db, "Unknown"), [true]);

    db.apply_sync_batch(second_batch(account, day(5), day(31), Vec::new())).unwrap();
    assert!(!db.in_source_overlap(db.account_link(account).unwrap()));
    db.transactions.push(in_file(account, 910, csv, booked("Bookshop", -800, day(28), None)));
    let entries = vec![
        booked("Unknown too", -998, day(22), Some("B3")),
        booked("BOOKSHOP 7", -800, day(29), Some("B4")),
        // Before the first day of the new source.
        booked("Too early", -997, day(20), Some("B5")),
    ];
    let summary = db.apply_sync_batch(second_batch(account, day(18), in_june(5), entries)).unwrap();

    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates, summary.new_transactions), (1, 0, 1));
    assert_eq!(marked(&db, "Unknown too"), [false]);
    assert!(find(&db, "Too early").is_empty());
}

/// One file has a payment announced, another one a booking of its amount
/// that day: the bank's booking is the announced one's, and marked, as it may
/// be the other's as well.
#[test]
fn a_booking_that_succeeds_a_file_s_pending_entry_is_kept_and_marked() {
    use crate::ImportFormat::{Csv, Mt940};
    for (shop, matched) in [("Card Shop", true), ("Card Shop later", false)] {
        let (mut db, account) = setup();
        let on = if matched { day(15) } else { day(17) };
        db.transactions.push(in_file(account, 901, Csv, booked(shop, -700, on, None)));
        db.transactions.push(in_file(account, 902, Mt940, pending("Hotel", -700, day(15))));
        let mut sync = second_batch(account, day(16), day(25), vec![booked("Hotel", -700, day(15), Some("B1"))]);
        sync.connection_id = CONNECTION;
        sync.transactions.as_mut().unwrap().from = day(5);

        let summary = db.apply_sync_batch(sync).unwrap();

        assert_eq!((summary.updated_pending, summary.possible_duplicates, summary.matched_elsewhere.count), (1, 1, 0));
        let hotel = find(&db, "Hotel");
        assert_eq!(hotel.len(), 1);
        assert!(hotel[0].status.is_booked() && hotel[0].extras.has(keys::POSSIBLE_DUPLICATE), "{shop}");
        assert_eq!(find(&db, shop).len(), 1);
    }
}

/// A file's booking that the user moved to another account isn't in the
/// synchronized one: the bank's is, and is marked, as it may be the same.
#[test]
fn a_file_s_booking_in_another_account_only_marks() {
    let (mut db, account) = setup();
    let other = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    db.transactions.push(in_file(account, 901, crate::ImportFormat::Csv, booked("Card Shop", -700, day(15), None)));
    db.transactions.make_mut(0).account_id = other;
    let mut sync = second_batch(account, day(5), day(25), vec![booked("SHOP 12", -700, day(15), Some("B1"))]);
    sync.connection_id = CONNECTION;

    let summary = db.apply_sync_batch(sync).unwrap();

    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
    let here = of_account(&db, account);
    assert_eq!(here.len(), 1);
    assert!(here[0].extras.has(keys::POSSIBLE_DUPLICATE));
}

#[test]
fn of_those_left_out_three_are_named_the_doubtful_ones_first() {
    let named = |pairs: &[(u32, &str, &str)]| {
        let entry = |on: u32, party: &str| booked(party, -i64::from(on), day(on), None);
        let pairs: Vec<_> = pairs.iter().map(|&(on, bank, file)| (entry(on, bank), entry(on, file))).collect();
        let matched = MatchedElsewhere::of(pairs.iter().map(|(entry, booking)| (entry, booking)));
        assert_eq!(matched.count, pairs.len());
        for entry in &matched.first {
            assert_eq!(entry.amount, eur(-i64::from(entry.day.day())));
        }
        matched.first.into_iter().map(|entry| (entry.day, entry.counterparty)).collect::<Vec<_>>()
    };
    let shop = |on| (day(on), "Shop".to_owned());

    assert_eq!(named(&[3, 9, 1, 7, 5].map(|on| (on, " Shop ", "SHOP"))), [9, 7, 5].map(shop));
    // Only the amount and the day say that these are the same.
    let doubtful = [(3, "Shop", "Shop"), (9, "Shop", "Shop"), (1, "Shop", " "), (7, "Shop", "Shop"), (2, "", "Shop")];
    assert_eq!(named(&doubtful), [(day(2), String::new()), shop(1), shop(9)]);
}
