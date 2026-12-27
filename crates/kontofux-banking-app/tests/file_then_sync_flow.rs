/* file_then_sync_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A statement file first, the bank second: an account whose bookings were
//! imported from a table and that is linked to its bank then. Its syncs
//! leave out what is certainly in the account already and mark the rest,
//! and afterwards only new bookings come in, whatever the user does.

mod support;

use kontofux_banking_app::sync::FIRST_SYNC_DAYS;
use kontofux_core::{Transaction, TransactionSource};

use crate::support::{payment, Account, Payment};

/// Payments from `from` on as both the file and the bank know them: one a
/// day, every fifth of the same amount, and every third day one that the
/// bank books one or two days later.
fn payments_since(from: i64) -> Vec<Payment> {
    let mut payments = Vec::new();
    for day in from..=20 {
        let minor = if day.rem_euclid(5) == 0 { -290 } else { -1_000 - 7 * (day - from) };
        payments.push(payment(&format!("shop {day}"), minor, day));
        if day.rem_euclid(3) == 0 {
            let later = day + day.rem_euclid(2) + 1;
            let kiosk = payment(&format!("kiosk {day}"), -20_000 - (day - from), day);
            payments.push(Payment { date: later, listed: later, ..kiosk });
        }
    }
    payments
}

/// An account with the file of day 0 from `from` on, linked to the bank
/// that day; the import.
fn imported(from: i64, payments: &[Payment], references: bool) -> (Account, u64) {
    let mut account = Account::unlinked(references);
    let import = account.import(0, from, payments).batch.unwrap();
    account.link(2);
    (account, import)
}

/// The first day of the first sync on `day`.
fn first_day(day: i64) -> i64 {
    day + 1 - FIRST_SYNC_DAYS
}

/// Synchronizes on each day after `first` for two weeks: what is stored
/// changes only by what the bank lists that day.
fn only_new_bookings_come(account: &mut Account, first: i64, payments: &[Payment]) {
    let mut before = account.stored();
    for day in first + 1..=first + 15 {
        account.sync(day, payments);
        let now = account.stored();
        let gone: Vec<_> = before.iter().filter(|(id, was)| now.get(id) != Some(was)).collect();
        assert!(gone.is_empty(), "first {first}, day {day}: gone or changed: {gone:?}");
        let mut came: Vec<String> =
            now.iter().filter(|(id, _)| !before.contains_key(id)).map(|(_, (who, ..))| who.clone()).collect();
        let listed = payments.iter().filter(|payment| payment.listed == day);
        let mut new: Vec<String> = listed.map(|payment| payment.name.to_uppercase()).collect();
        came.sort();
        new.sort();
        assert_eq!(came, new, "first {first}, day {day}");
        before = now;
    }
}

/// Whether a first sync on `day` can't be sure about a payment: a booking up
/// to three days from the file's may lie outside of what it reads.
fn at_the_edge(payment: &Payment, day: i64) -> bool {
    let in_file = payment.earlier.unwrap();
    in_file - 3 < first_day(day) || in_file + 3 > day
}

#[test]
fn a_table_up_to_today_then_daily_syncs() {
    for (first, references) in [(0, true), (0, false), (2, true), (5, false)] {
        let mut payments = payments_since(-200);
        let (mut account, _) = imported(-200, &payments, references);

        let summary = account.sync(first, &payments);

        let mut sure = 0;
        for payment in payments.iter().filter(|payment| payment.earlier.unwrap() <= 0 && payment.listed <= first) {
            let mut expected = vec![(payment.name.clone(), false)];
            if payment.date >= first_day(first) {
                match at_the_edge(payment, first) {
                    true => expected.push((payment.name.to_uppercase(), true)),
                    false => sure += 1,
                }
            }
            assert_eq!(account.copies(&payment.name), expected, "first {first}");
        }
        assert_eq!(summary.matched_elsewhere, sure);
        assert!(sure > 80, "{sure}");

        // Listed later with an earlier day: beside a payment of the file of
        // that amount, and one of an amount of its own.
        let noted = format!("shop {}", first - 6);
        let twin = payments.iter().find(|payment| payment.name == noted).unwrap().clone();
        payments.push(Payment { name: "twin".into(), earlier: None, listed: first + 3, ..twin });
        payments.push(Payment { earlier: None, listed: first + 5, ..payment("late", -77_777, first - 4) });
        only_new_bookings_come(&mut account, first, &payments);
        assert_eq!(account.copies("late"), [("LATE".to_owned(), false)], "nothing it may be");
    }
}

/// A file with years of bookings, and those from before the first sync
/// fetched from the bank later.
#[test]
fn an_older_file_then_older_transactions_from_the_bank() {
    let payments = payments_since(-400);
    let (mut account, _) = imported(-400, &payments, true);
    account.sync(0, &payments);
    let after_first = account.stored();

    let summary = account.sync_from(1, Some(-390), &payments);

    assert!(summary.matched_elsewhere > 380, "{summary:?}");
    let now = account.stored();
    assert!(after_first.iter().all(|(id, was)| now.get(id) == Some(was)), "nothing the first sync did changed");
    for payment in payments.iter().filter(|payment| payment.earlier.unwrap() <= 0) {
        let copies = account.copies(&payment.name);
        let edge = payment.date >= -390 && payment.earlier.unwrap() - 3 < -390
            || payment.date >= first_day(0) && at_the_edge(payment, 0) && payment.listed <= 0;
        assert!(copies.contains(&(payment.name.clone(), false)));
        if edge {
            assert_eq!(copies.len(), 2, "{copies:?}");
            assert!(copies.contains(&(payment.name.to_uppercase(), true)), "{copies:?}");
        } else if payment.listed <= 0 {
            assert_eq!(copies.len(), 1, "{copies:?}");
        }
    }
    let again = account.sync_from(2, Some(-390), &payments);
    assert_eq!((again.matched_elsewhere, again.possible_duplicates), (0, 0), "said once");
    only_new_bookings_come(&mut account, 2, &payments);
}

#[test]
fn a_booking_only_one_of_them_has_is_there_once_and_unmarked() {
    let mut payments = payments_since(-60);
    payments.push(Payment { listed: 99, ..payment("only in the file", -91_000, -30) });
    payments.push(Payment { earlier: None, ..payment("only at the bank", -92_000, -30) });
    let (mut account, _) = imported(-60, &payments, true);

    account.sync(0, &payments);
    only_new_bookings_come(&mut account, 0, &payments);

    assert_eq!(account.copies("only in the file"), [("only in the file".to_owned(), false)]);
    assert_eq!(account.copies("only at the bank"), [("ONLY AT THE BANK".to_owned(), false)]);
}

/// Announced by the bank, booked in the file: marked while it is both, and
/// the file's booking alone once the bank books it, with what the user added.
#[test]
fn an_announced_payment_of_the_file_ends_in_its_booking() {
    let mut payments = payments_since(-60);
    payments.push(Payment { listed: 4, pending: Some(0), ..payment("hotel", -61_000, -4) });
    payments.push(Payment { earlier: None, listed: 5, pending: Some(0), ..payment("taxi", -62_000, -4) });
    let (mut account, _) = imported(-60, &payments, true);

    account.sync(0, &payments);
    assert_eq!(account.copies("hotel"), [("hotel".to_owned(), false), ("HOTEL".to_owned(), true)]);
    assert_eq!(account.copies("taxi"), [("TAXI".to_owned(), false)]);
    let announced = account.db.transactions.iter().position(|tx| tx.counterparty == "HOTEL").unwrap();
    account.db.transactions.make_mut(announced).comment = Some("with Erika".into());
    for day in 1..=15 {
        account.sync(day, &payments);
    }

    let booked = |who: &str| -> Vec<Transaction> {
        let of_it = account.db.transactions.iter().filter(|tx| tx.counterparty.eq_ignore_ascii_case(who));
        of_it.cloned().collect()
    };
    let [hotel] = &booked("hotel")[..] else { panic!("{:?}", booked("hotel")) };
    assert!(hotel.status.is_booked() && matches!(hotel.provenance.source, TransactionSource::FileImport(_)));
    assert_eq!(hotel.comment.as_deref(), Some("with Erika"));
    let [taxi] = &booked("taxi")[..] else { panic!("{:?}", booked("taxi")) };
    assert!(taxi.status.is_booked());
}

/// Two real payments of an amount on a day can't be told apart: the bank's
/// are kept and marked, whether the file has both or one of them.
#[test]
fn two_equal_payments_on_a_day_are_kept_and_marked() {
    for in_file in [2, 1] {
        let mut payments = payments_since(-60);
        for (index, name) in ["ticket one", "ticket two"].into_iter().enumerate() {
            let earlier = (index < in_file).then_some(-20);
            payments.push(Payment { earlier, ..payment(name, -93_000, -20) });
        }
        let (mut account, _) = imported(-60, &payments, true);

        account.sync(0, &payments);
        only_new_bookings_come(&mut account, 0, &payments);

        for (index, name) in ["ticket one", "ticket two"].into_iter().enumerate() {
            let copies = account.copies(name);
            assert!(copies.contains(&(name.to_uppercase(), true)), "{in_file} in the file: {copies:?}");
            assert_eq!(copies.len(), 1 + usize::from(index < in_file), "{copies:?}");
        }
    }
}

#[test]
fn the_same_file_again_brings_nothing_new() {
    let payments = payments_since(-60);
    let (mut account, first) = imported(-60, &payments, true);
    account.sync(0, &payments);
    account.sync(3, &payments);
    let before = account.stored();

    let again = account.import(0, -60, &payments);
    account.sync(4, &payments);

    assert_eq!((again.summaries[0].imported, again.summaries[0].possible_duplicates), (0, 0));
    let new: Vec<_> = account.stored().into_iter().filter(|(id, _)| !before.contains_key(id)).collect();
    assert!(new.iter().all(|(_, (who, ..))| who == "SHOP 4" || who == "KIOSK 3"), "{new:?}");
    // The first import goes: what both hold is the second's, or the bank's.
    account.db.remove_import(first).unwrap().unwrap();
    assert_eq!(account.stored().len(), before.len() + new.len());
}

/// Every payment the bank lists as booked between its first synchronized
/// day and `day` is there exactly once.
fn assert_each_once(account: &Account, day: i64, payments: &[Payment], state: &str) {
    for payment in payments.iter().filter(|payment| payment.listed <= day && payment.date >= first_day(0)) {
        assert_eq!(account.copies(&payment.name).len(), 1, "{state}: {}", payment.name);
    }
}

#[test]
fn removing_the_import_leaves_every_booking_of_the_bank_once() {
    let payments = || {
        let mut payments = payments_since(-120);
        payments.push(Payment { listed: 999, ..payment("only in the file", -91_000, -30) });
        payments
    };
    let removed = |account: &mut Account, import: u64| {
        account.db.remove_import(import).unwrap().unwrap();
        assert!(account.copies("only in the file").is_empty(), "nothing but the file had it");
    };

    // Before any sync: all of it goes, and the bank brings its own.
    let payments = payments();
    let (mut account, import) = imported(-120, &payments, true);
    removed(&mut account, import);
    assert!(account.stored().is_empty());
    account.sync(0, &payments);
    assert_each_once(&account, 0, &payments, "before any sync");

    // After the first sync, and after two weeks of them.
    for days in [0, 15] {
        let (mut account, import) = imported(-120, &payments, true);
        for day in 0..=days {
            account.sync(day, &payments);
        }
        removed(&mut account, import);
        assert_each_once(&account, days, &payments, "after syncs");
        account.sync(days + 1, &payments);
        assert_each_once(&account, days + 1, &payments, "after syncs and one more");
    }

    // After older transactions were fetched, which stay too.
    let (mut account, import) = imported(-120, &payments, true);
    account.sync(0, &payments);
    account.sync_from(1, Some(-119), &payments);
    removed(&mut account, import);
    for payment in payments.iter().filter(|payment| payment.date >= -119 && payment.listed <= 1) {
        assert_eq!(account.copies(&payment.name).len(), 1, "older: {}", payment.name);
    }

    // The user sorted the marked ones out before: deleted the bank's copy of
    // one and the file's of another.
    let (mut account, import) = imported(-120, &payments, true);
    account.sync(0, &payments);
    account.delete("SHOP -1");
    account.delete("shop -2");
    account.sync(1, &payments);
    let planned = account.db.import_removal(import).unwrap();
    assert_eq!(planned.bank_copy_deleted.len(), 1, "{planned:?}");
    removed(&mut account, import);
    account.sync(2, &payments);
    assert_each_once(&account, 2, &payments, "sorted out");
    assert_eq!(account.copies("shop -1"), [("shop -1".to_owned(), false)]);
    assert_eq!(account.copies("shop -2"), [("SHOP -2".to_owned(), true)]);
}

/// Two accounts at one bank, a file for one of them: what the other account
/// stores is, to the last detail, what it stores without any file.
#[test]
fn an_account_without_a_file_stores_the_same_as_ever() {
    let theirs = || {
        let mut theirs = payments_since(-60);
        // Of the same days and amounts, and some that repeat.
        theirs.iter_mut().for_each(|payment| payment.name.insert_str(0, "savings "));
        theirs.push(Payment { pending: Some(0), listed: 6, ..payment("savings hotel", -61_000, -2) });
        theirs
    };
    let payments = payments_since(-60);
    let of_second = |with_file: bool| {
        let mut account = Account::unlinked(true);
        account.link(2);
        let second = account.add_second(theirs());
        if with_file {
            account.import(0, -60, &payments);
        }
        for day in 0..=15 {
            account.sync(day, &payments);
        }
        let mut stored: Vec<Transaction> =
            account.db.transactions.iter().filter(|tx| tx.account_id == second).cloned().collect();
        // Numbered over both accounts.
        stored.iter_mut().for_each(|tx| tx.id = 0);
        stored
    };

    let with_file = of_second(true);

    assert_eq!(with_file, of_second(false));
    assert!(with_file.iter().all(|tx| tx.extras.is_empty() && tx.provenance.import_batch.is_none()));
    assert!(with_file.len() > 90);
}
