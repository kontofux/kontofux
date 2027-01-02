/* sync/tests/batches.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A booking of several payments that one source reports as its total and
//! another payment by payment.

use super::*;
use crate::extras::ExactAmount;
use crate::{BankExtras, ImportFormat, PossibleDuplicateOf};

const TOTAL: i64 = -60_000;
const AMOUNTS: [i64; 3] = [-10_000, -20_000, -30_000];

/// The booking as one.
fn total(on: u32) -> Transaction {
    booked("Sammelüberweisung", TOTAL, day(on), Some("T1"))
}

/// Its payments as the bank's data are read: each numbered by the booking's
/// reference, and of `count`.
fn parts_of(amounts: &[i64], on: u32, count: i64) -> Vec<Transaction> {
    let part = |(index, &amount): (usize, &i64)| {
        let mut tx = booked(&format!("Payee {index}"), amount, day(on), Some(&format!("B1#{index}")));
        tx.extras = BankExtras::builder().put(keys::BATCH_COUNT, count).clone().build();
        tx
    };
    amounts.iter().enumerate().map(part).collect()
}

fn parts(on: u32) -> Vec<Transaction> {
    parts_of(&AMOUNTS, on, 3)
}

/// Each with the change `change` makes to its index and it.
fn changed(mut parts: Vec<Transaction>, change: impl Fn(usize, &mut Transaction)) -> Vec<Transaction> {
    parts.iter_mut().enumerate().for_each(|(index, tx)| change(index, tx));
    parts
}

fn import_as(db: &mut Database, account: u64, format: ImportFormat, entries: Vec<Transaction>) -> crate::ImportSummary {
    let source = TransactionSource::FileImport(format);
    let of_file = |mut tx: Transaction| {
        tx.provenance.source = source;
        tx
    };
    let file =
        ParsedStatement { transactions: entries.into_iter().map(of_file).collect(), ..ParsedStatement::default() };
    db.import_transactions(&file, account, IMPORT_DAY, Timestamp(0))
}

fn marks(db: &Database) -> Vec<(i64, bool)> {
    let marked = |tx: &Transaction| tx.extras.has(keys::POSSIBLE_DUPLICATE);
    let mut marks: Vec<(i64, bool)> = db.transactions.iter().map(|tx| (tx.amount.minor(), marked(tx))).collect();
    marks.sort_unstable();
    marks
}

/// How many entries a file brings `file` and a sync then `bank`, and how many
/// of the sync's are marked. Nothing is ever left out.
fn file_first(file: Vec<Transaction>, bank: Vec<Transaction>) -> usize {
    let (mut db, account) = setup();
    let (in_file, at_bank) = (file.len(), bank.len());
    import_as(&mut db, account, ImportFormat::Camt, file);
    let summary = db.apply_sync_batch(batch(account, bank)).unwrap();
    assert_eq!((summary.new_transactions, db.transactions.len()), (at_bank, in_file + at_bank));
    assert_eq!(marks(&db).iter().filter(|(_, marked)| *marked).count(), summary.possible_duplicates);
    summary.possible_duplicates
}

/// The same with the sync first and a file after it.
fn bank_first(bank: Vec<Transaction>, file: Vec<Transaction>) -> usize {
    let (mut db, account) = setup();
    let (in_file, at_bank) = (file.len(), bank.len());
    db.apply_sync_batch(batch(account, bank)).unwrap();
    let summary = import_as(&mut db, account, ImportFormat::Camt, file);
    assert_eq!((summary.imported, db.transactions.len()), (in_file, in_file + at_bank));
    assert_eq!(marks(&db).iter().filter(|(_, marked)| *marked).count(), summary.possible_duplicates);
    assert_eq!(summary.certainly_new(), in_file - summary.possible_duplicates);
    summary.possible_duplicates
}

/// The marks after either order.
fn both(first: &[Transaction], second: &[Transaction]) -> [usize; 2] {
    [file_first(first.to_vec(), second.to_vec()), bank_first(first.to_vec(), second.to_vec())]
}

#[test]
fn the_payments_of_a_booking_the_account_has_as_one_are_marked() {
    for on in [9, 12, 15] {
        assert_eq!(both(&[total(12)], &parts(on)), [3, 3], "total first, the {on}th");
        assert_eq!(both(&parts(12), &[total(on)]), [1, 1], "payments first, the {on}th");
    }
    for on in [8, 16] {
        assert_eq!(both(&[total(12)], &parts(on)), [0, 0], "total first, the {on}th");
        assert_eq!(both(&parts(12), &[total(on)]), [0, 0], "payments first, the {on}th");
    }
}

/// Nothing but the payments of one booking is added up, and only if all of
/// them are there.
#[test]
fn only_all_payments_of_one_booking_count() {
    let cases: Vec<(&str, Vec<Transaction>)> = vec![
        ("one cent off", parts_of(&[-10_000, -20_000, -30_001], 12, 3)),
        ("one missing", parts_of(&AMOUNTS, 12, 4)),
        ("one missing, the rest adds up", parts_of(&[-20_000, -40_000], 12, 3)),
        ("no booking named", changed(parts(12), |_, tx| tx.provenance.bank_ref = None)),
        ("another reference", changed(parts(12), |i, tx| tx.provenance.bank_ref = Some(format!("B{i}#{i}")))),
        ("a reference with no number", changed(parts(12), |i, tx| tx.provenance.bank_ref = Some(format!("B1#x{i}")))),
        ("another day", changed(parts(12), |i, tx| tx.booking_date = day(12 + u32::from(i == 0)))),
        (
            "another count",
            changed(parts(12), |i, tx| {
                tx.extras = BankExtras::builder().put(keys::BATCH_COUNT, 3 + i as i64).clone().build();
            }),
        ),
        ("one payment", parts_of(&[TOTAL], 12, 1)),
    ];
    for (what, parts) in cases {
        let equal = usize::from(parts.len() == 1);
        assert_eq!(both(&[total(12)], &parts)[0], equal, "{what}");
        assert_eq!(both(&parts, &[total(12)])[0], equal, "{what}, payments first");
    }
    // One of them pending: not all are booked.
    let pending = changed(parts(12), |i, tx| {
        if i == 1 {
            tx.status = BookingStatus::Pending;
        }
    });
    assert_eq!(file_first(vec![total(12)], pending), 0);
    // A payment of another booking is no total.
    let other = Transaction {
        provenance: TransactionProvenance { bank_ref: Some("C#1".into()), ..Default::default() },
        ..total(12)
    };
    assert_eq!(both(&[other], &parts(12)), [0, 0]);
}

/// How the payments say which booking they are of.
#[test]
fn a_booking_is_named_by_its_reference_or_its_batch() {
    let amount = |minor| ExactAmount::of(eur(minor)).unwrap();
    let named = |change: &dyn Fn(&mut Transaction, &mut crate::extras::ExtrasBuilder)| {
        changed(parts(12), |i, tx| {
            // Some have a reference of their own.
            tx.provenance.bank_ref = (i > 0).then(|| format!("P{i}"));
            let mut extras = BankExtras::builder();
            extras.put(keys::BATCH_COUNT, 3);
            change(tx, &mut extras);
            tx.extras = extras.build();
        })
    };
    let by_booking = named(&|_, extras| _ = extras.text(keys::BOOKING_REFERENCE, "B1"));
    assert_eq!(both(&[total(12)], &by_booking), [3, 3]);
    let in_batch = named(&|tx, extras| {
        tx.batch_reference = Some("RUN 7".into());
        extras.put(keys::BATCH_TOTAL, amount(TOTAL));
    });
    assert_eq!(both(&[total(12)], &in_batch), [3, 3]);
    assert_eq!(both(&in_batch, &[total(12)]), [1, 1]);
    // Transactions of one batch that don't say they are only a part of it.
    let whole = named(&|tx, _| tx.batch_reference = Some("RUN 7".into()));
    assert_eq!(both(&[total(12)], &whole), [0, 0]);
    // Nor are they all of it for certain if it doesn't say how many it has.
    let unnumbered = changed(in_batch.clone(), |_, tx| {
        tx.extras = BankExtras::builder().put(keys::BATCH_TOTAL, amount(TOTAL)).clone().build();
    });
    assert_eq!(both(&[total(12)], &unnumbered), [0, 0]);
    // Without the number of payments, as stored by earlier versions.
    let uncounted = changed(parts(12), |_, tx| tx.extras = BankExtras::default());
    assert_eq!(both(&uncounted, &[total(12)]), [1, 1]);
    // Its own reference for some, numbered for the others.
    let mixed = changed(parts(12), |i, tx| {
        if i == 1 {
            tx.provenance.bank_ref = Some("P1".into());
            tx.extras = tx.extras.edit().text(keys::BOOKING_REFERENCE, "B1").clone().build();
        }
    });
    assert_eq!(both(&[total(12)], &mixed), [3, 3]);
}

/// A total is one whatever it says of its batch: also if it lists its
/// payments, or names another amount for them.
#[test]
fn a_total_with_its_payments_listed_or_a_fee_is_marked_too() {
    let payment = crate::extras::Record::builder().text(keys::NAME, "Erika").clone().build().unwrap();
    let with = |change: &dyn Fn(&mut crate::extras::ExtrasBuilder)| {
        let mut extras = BankExtras::builder();
        extras.put(keys::BATCH_COUNT, 3);
        change(&mut extras);
        Transaction { batch_reference: Some("RUN 7".into()), extras: extras.build(), ..total(12) }
    };
    let listed = with(&|extras| _ = extras.records(keys::PARTS, vec![payment.clone(), payment.clone()]));
    let fee = with(&|extras| _ = extras.put(keys::BATCH_TOTAL, ExactAmount::of(eur(-59_900)).unwrap()));
    for total in [listed, fee] {
        assert_eq!(both(std::slice::from_ref(&total), &parts(12)), [3, 3]);
        assert_eq!(both(&parts(12), &[total]), [1, 1]);
    }
}

/// Which one of two it is can't be told: all are kept and marked.
#[test]
fn two_equal_totals_on_a_day_are_marked_both() {
    let second = |on| Transaction { counterparty: "Lohnlauf".into(), ..booked("Lohnlauf", TOTAL, day(on), Some("T2")) };
    assert_eq!(both(&parts(12), &[total(12), second(12)]), [2, 2]);
    assert_eq!(both(&[total(12), second(12)], &parts(12)), [3, 3]);
}

#[test]
fn data_of_one_source_mark_nothing() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![total(12)])).unwrap();
    assert_eq!(db.apply_sync_batch(batch(account, parts(12))).unwrap().possible_duplicates, 0);

    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![total(12)]);
    assert_eq!(import_as(&mut db, account, ImportFormat::Camt, parts(12)).possible_duplicates, 0);
    // Also where the syncs are compared with a file.
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![booked("Kiosk", -5, day(12), None)]);
    db.apply_sync_batch(batch(account, vec![total(12)])).unwrap();
    assert_eq!(db.apply_sync_batch(batch(account, parts(12))).unwrap().possible_duplicates, 0);
    // Payments from two sources are no one's booking.
    let (mut db, account) = setup();
    let mut first = parts(12);
    let rest = first.split_off(1);
    import_as(&mut db, account, ImportFormat::Camt, first);
    import_as(&mut db, account, ImportFormat::Mt940, rest);
    assert_eq!(db.apply_sync_batch(batch(account, vec![total(12)])).unwrap().possible_duplicates, 0);
}

/// Then the money counts once.
#[test]
fn a_deleted_total_or_payment_marks_nothing() {
    for (first, second) in [(vec![total(12)], parts(12)), (parts(12), vec![total(12)])] {
        let (mut db, account) = setup();
        import_as(&mut db, account, ImportFormat::Camt, first);
        let id = db.transactions[0].id;
        db.remove_transaction(id).unwrap();
        let new = second.len();
        let summary = db.apply_sync_batch(batch(account, second)).unwrap();
        assert_eq!((summary.new_transactions, summary.possible_duplicates), (new, 0));
    }
}

/// A total an entry is known to be isn't the payments' as well.
#[test]
fn a_total_the_bank_reports_itself_is_not_that_of_other_payments() {
    let mut reported = parts(12);
    reported.push(total(12));
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![total(12)]);
    let summary = db.apply_sync_batch(batch(account, reported)).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates, summary.possible_duplicates), (3, 1, 0));

    // Recognised only by its amount, day and name, in a complete report.
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![booked("Sammler", TOTAL, day(14), None)]);
    let mut reported = parts(14);
    reported.push(Transaction { purpose: "Lauf".into(), ..booked("Sammler", TOTAL, day(14), None) });
    let mut sync = batch(account, reported);
    (sync.transactions.as_mut().unwrap().from, sync.transactions.as_mut().unwrap().to) = (day(1), day(20));
    let summary = db.apply_sync_batch(sync).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (1, 0));
}

/// The marks stay as the user settles them, whatever is read again.
#[test]
fn reading_them_again_marks_nothing_anew() {
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![total(12)]);
    db.apply_sync_batch(batch(account, parts(12))).unwrap();
    assert_eq!(marks(&db), [(TOTAL, false), (-30_000, true), (-20_000, true), (-10_000, true)]);
    let all: HashSet<u64> = db.transactions.iter().map(|tx| tx.id).collect();
    db.set_transactions_reviewed(&all, true);
    let before = db.transactions.clone();
    let summary = db.apply_sync_batch(batch(account, parts(12))).unwrap();
    assert_eq!((summary.new_transactions, summary.possible_duplicates), (0, 0));
    assert_eq!(import_as(&mut db, account, ImportFormat::Camt, vec![total(12)]).possible_duplicates, 0);
    assert_eq!(db.transactions, before);
}

/// An entry of an import that is paired with another booking, too, counts
/// once.
#[test]
fn an_entry_that_may_be_two_things_counts_once() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![total(12), booked("Somebody", -10_000, day(12), None)])).unwrap();
    let summary = import_as(&mut db, account, ImportFormat::Camt, parts(12));
    assert_eq!((summary.imported, summary.possible_duplicates), (3, 3));
}

/// Amounts that can't be added up are no booking's.
#[test]
fn a_sum_out_of_range_is_ignored() {
    assert_eq!(both(&[total(12)], &parts_of(&[i64::MIN, -1, 1], 12, 3)), [0, 0]);
}

/// One payment alone is no batch: where the user said that it isn't the
/// booking of its amount, that is settled.
#[test]
fn a_single_payment_the_user_imported_is_not_marked() {
    use crate::import::{DuplicateDecision, DuplicateDecisions};
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![total(12)])).unwrap();
    let mut alone = booked("Payee", TOTAL, day(12), Some("B1#0"));
    alone.provenance.source = TransactionSource::FileImport(ImportFormat::Camt);
    let file = ParsedStatement { transactions: vec![alone], ..ParsedStatement::default() };
    let parts = [crate::ImportPart { position: 0, statement: &file, account_id: account }];
    let found = db.clone().import_parts(&parts, &DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0));
    let mut decisions = DuplicateDecisions::default();
    decisions.decide(&found.possible_duplicates[0], DuplicateDecision::Import);
    db.import_parts(&parts, &decisions, IMPORT_DAY, Timestamp(0));
    assert_eq!(marks(&db), [(TOTAL, false), (TOTAL, false)]);
}

/// The same the other way round: payments the bank reports itself aren't a
/// total's as well, but one it doesn't report may be.
#[test]
fn payments_the_bank_reports_itself_are_not_those_of_another_total() {
    for (reported, marked) in [(3, 0), (2, 1)] {
        let (mut db, account) = setup();
        import_as(&mut db, account, ImportFormat::Camt, parts(12));
        let mut entries = parts(12);
        entries.truncate(reported);
        entries.push(total(12));
        let summary = db.apply_sync_batch(batch(account, entries)).unwrap();
        let counts = (summary.new_transactions, summary.duplicates, summary.possible_duplicates);
        assert_eq!(counts, (1, reported, marked));
    }
}

/// Also if another statement of the file names the total.
#[test]
fn a_total_in_another_statement_of_the_file_is_that_one() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![total(12)])).unwrap();
    let in_file = |mut tx: Transaction| {
        tx.provenance.source = TransactionSource::FileImport(ImportFormat::Camt);
        tx
    };
    let statement = |entries: Vec<Transaction>| ParsedStatement {
        transactions: entries.into_iter().map(in_file).collect(),
        ..ParsedStatement::default()
    };
    let file = [statement(parts(12)), statement(vec![total(12)])];
    let parts: Vec<crate::ImportPart<'_>> = (0..2)
        .map(|position| crate::ImportPart { position, statement: &file[position], account_id: account })
        .collect();
    let outcome = db.import_parts(&parts, &crate::import::DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0));
    let counts = outcome.summaries.iter().map(|summary| (summary.imported, summary.possible_duplicates));
    assert_eq!(counts.collect::<Vec<_>>(), [(3, 0), (0, 0)]);
}

/// What each transaction of `db` may be there twice as, by amount.
fn versions(db: &Database) -> Vec<(i64, Option<PossibleDuplicateOf>)> {
    let mut versions: Vec<_> =
        db.transactions.iter().map(|tx| (tx.amount.minor(), db.possible_duplicate_of(tx))).collect();
    versions.sort_by_key(|(amount, _)| *amount);
    versions
}

/// Checks `second` marked beside `first`, a file first and a sync first.
fn in_either_order(first: &[Transaction], second: &[Transaction], check: impl Fn(Database)) {
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, first.to_vec());
    db.apply_sync_batch(batch(account, second.to_vec())).unwrap();
    check(db);
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, first.to_vec())).unwrap();
    import_as(&mut db, account, ImportFormat::Camt, second.to_vec());
    check(db);
}

/// The same of the marked ones only.
fn left(db: &Database) -> Vec<(i64, PossibleDuplicateOf)> {
    versions(db).into_iter().filter_map(|(amount, version)| Some((amount, version?))).collect()
}

fn id_of(db: &Database, amount: i64) -> u64 {
    db.transactions.iter().find(|tx| tx.amount == eur(amount)).unwrap().id
}

#[test]
fn a_marked_payment_names_the_total_and_a_marked_total_its_payments() {
    let of_total = Some(PossibleDuplicateOf::Total { amount: eur(TOTAL), day: day(13), whole: true });
    in_either_order(&[total(13)], &parts(12), |db| {
        assert_eq!(versions(&db), [(TOTAL, None), (-30_000, of_total), (-20_000, of_total), (-10_000, of_total)]);
    });
    in_either_order(&parts(12), &[total(13)], |db| {
        let of_payments = Some(PossibleDuplicateOf::Payments { count: 3, whole: true });
        assert_eq!(versions(&db), [(TOTAL, of_payments), (-30_000, None), (-20_000, None), (-10_000, None)]);
    });
    // Of two, the nearer one.
    in_either_order(&[total(15), total(13)], &parts(12), |db| {
        assert_eq!(db.possible_duplicate_of(db.transaction(id_of(&db, -10_000)).unwrap()), of_total);
    });
}

/// Once a version is gone, nothing says any more that one of two is to be
/// deleted.
#[test]
fn a_payment_whose_total_is_gone_is_no_longer_there_twice() {
    use PossibleDuplicateOf::Gone;
    in_either_order(&[total(13)], &parts(12), |mut db| {
        db.remove_transaction(id_of(&db, TOTAL)).unwrap();
        assert_eq!(left(&db), [(-30_000, Gone), (-20_000, Gone), (-10_000, Gone)]);
    });
    in_either_order(&parts(12), &[total(13)], |mut db| {
        let payments: HashSet<u64> = AMOUNTS.iter().map(|&amount| id_of(&db, amount)).collect();
        db.remove_transactions(&payments).unwrap();
        assert_eq!(left(&db), [(TOTAL, Gone)]);
    });
    // Moved to another account, it isn't this one's.
    in_either_order(&[total(13)], &parts(12), |mut db| {
        let other = db.add_account("Bank", "Other".into(), crate::AccountType::Checking, eur(0));
        let id = id_of(&db, TOTAL);
        db.transaction_mut(id).unwrap().account_id = other;
        assert_eq!(left(&db), [(-30_000, Gone), (-20_000, Gone), (-10_000, Gone)]);
    });
}

/// Payments of a booking whose total the bank names for each of them.
fn parts_naming_the_total(on: u32) -> Vec<Transaction> {
    let amount = ExactAmount::of(eur(TOTAL)).unwrap();
    changed(parts(on), |_, tx| tx.extras = tx.extras.edit().put(keys::BATCH_TOTAL, amount).clone().build())
}

/// While some of the payments are left, the money of those is there twice, and
/// only the total has all of it.
#[test]
fn payments_partly_deleted_still_belong_to_the_total() {
    use PossibleDuplicateOf::{Gone, Payments, PerhapsTotal, Total};
    let of_total = Total { amount: eur(TOTAL), day: day(13), whole: false };
    // Also where only their batch is named, down to the last payment.
    let by_batch = changed(parts_naming_the_total(12), |_, tx| {
        (tx.provenance.bank_ref, tx.batch_reference) = (None, Some("RUN 7".into()));
    });
    for (parts, expected) in [(parts_naming_the_total(12), of_total), (by_batch, of_total), (parts(12), PerhapsTotal)] {
        in_either_order(&[total(13)], &parts, |mut db| {
            db.remove_transaction(id_of(&db, -10_000)).unwrap();
            assert_eq!(left(&db), [(-30_000, expected), (-20_000, expected)]);
            db.remove_transaction(id_of(&db, -20_000)).unwrap();
            assert_eq!(left(&db), [(-30_000, expected)]);
            db.remove_transaction(id_of(&db, TOTAL)).unwrap();
            assert_eq!(left(&db), [(-30_000, Gone)]);
        });
        in_either_order(&parts, &[total(13)], |mut db| {
            for (amount, count) in [(-10_000, 2), (-20_000, 1)] {
                db.remove_transaction(id_of(&db, amount)).unwrap();
                assert_eq!(left(&db), [(TOTAL, Payments { count, whole: false })]);
            }
        });
    }
    // One of them changed: they no longer add up to it.
    in_either_order(&[total(13)], &parts_naming_the_total(12), |mut db| {
        let id = id_of(&db, -10_000);
        db.transaction_mut(id).unwrap().amount = eur(-9_000);
        assert_eq!(left(&db), [-30_000, -20_000, -9_000].map(|amount| (amount, of_total)));
    });
}

/// What is left of a booking is only said to be of a total it can be of.
#[test]
fn payments_partly_deleted_are_of_no_other_total() {
    use PossibleDuplicateOf::{Booking, Gone, PerhapsTotal};
    let other = |minor| booked("Miete", minor, day(13), None);
    // The bank names another total, or this is less than what is left.
    let cases = [
        (parts_naming_the_total(12), -70_000, Gone),
        (parts(12), -70_000, PerhapsTotal),
        (parts(12), -50_000, Gone),
        (parts(12), 70_000, Gone),
        (changed(parts(12), |_, tx| tx.extras = BankExtras::default()), -70_000, Gone),
        (parts(12), -30_000, Booking),
    ];
    for (parts, beside, expected) in cases {
        in_either_order(&[total(13), other(beside)], &parts, |mut db| {
            db.remove_transactions(&[id_of(&db, TOTAL), id_of(&db, -10_000)].into()).unwrap();
            let payment = db.transactions.iter().find(|tx| tx.counterparty == "Payee 2").unwrap();
            assert_eq!(db.possible_duplicate_of(payment), Some(expected), "{beside}");
        });
    }
    // A booking of its own amount says more than a total that may be theirs.
    in_either_order(&[total(13), other(-70_000), other(-30_000)], &parts(12), |mut db| {
        db.remove_transactions(&[id_of(&db, TOTAL), id_of(&db, -10_000)].into()).unwrap();
        let payment = |name| db.transactions.iter().find(|tx| tx.counterparty == name).unwrap();
        assert_eq!(db.possible_duplicate_of(payment("Payee 2")), Some(Booking));
        assert_eq!(db.possible_duplicate_of(payment("Payee 1")), Some(PerhapsTotal));
    });
    // Payments that add up to a total come before nearer ones that may be its.
    let nearer = changed(parts_of(&[-15_000, -25_000], 13, 3), |i, tx| {
        tx.provenance.bank_ref = Some(format!("B2#{i}"));
    });
    in_either_order(&[parts(12), nearer].concat(), &[total(13)], |db| {
        assert_eq!(left(&db), [(TOTAL, PossibleDuplicateOf::Payments { count: 3, whole: true })]);
    });
}

/// One payment alone that doesn't say of how many is a booking like any other,
/// and a payment of one booking is no total of another's.
#[test]
fn a_payment_is_neither_a_booking_s_total_nor_all_of_it() {
    use PossibleDuplicateOf::{Booking, Gone};
    let marked = |tx: Transaction| Transaction {
        extras: tx.extras.edit().mark(keys::POSSIBLE_DUPLICATE, true).clone().build(),
        ..tx
    };
    let alone = changed(parts_of(&[TOTAL], 12, 1), |_, tx| tx.extras = BankExtras::default());
    in_either_order(&[total(13)], &alone, |db| assert_eq!(left(&db), [(TOTAL, Booking)]));

    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, parts(12));
    let others = changed(parts_of(&[TOTAL, -500], 12, 2), |_, tx| *tx = marked(tx.clone()));
    db.apply_sync_batch(batch(account, others)).unwrap();
    assert_eq!(left(&db), [(TOTAL, Gone), (-500, Gone)]);
}

/// `tx` noted as the one that the connection reports another booking as.
fn note(db: &mut Database, amount: i64, connection_id: u64) {
    let id = id_of(db, amount);
    let text = format!("{connection_id} 2026-05-12 fp1:00112233445566778899aabbccddeeff#0 B7");
    let tx = db.transaction_mut(id).unwrap();
    tx.extras = tx.extras.edit().text(keys::ALSO_REPORTED_AS, text.as_str()).clone().build();
}

/// A total that stands for another one the bank reported isn't that of these
/// payments, nor are payments that do the total's.
#[test]
fn what_stands_for_another_booking_of_the_bank_is_no_other_version() {
    use PossibleDuplicateOf::{BothReported, Payments, Total};
    let after_sync = |first: Vec<Transaction>, second: Vec<Transaction>| {
        let (mut db, account) = setup();
        import_as(&mut db, account, ImportFormat::Camt, first);
        db.apply_sync_batch(batch(account, second)).unwrap();
        db
    };
    let of_total = Total { amount: eur(TOTAL), day: day(13), whole: true };
    for (connection, expected) in [(CONNECTION, BothReported), (CONNECTION + 1, of_total)] {
        let mut db = after_sync(vec![total(13)], parts(12));
        note(&mut db, TOTAL, connection);
        assert_eq!(left(&db), [-30_000, -20_000, -10_000].map(|amount| (amount, expected)));
    }
    let of_payments = Payments { count: 3, whole: true };
    for (connection, expected) in [(CONNECTION, BothReported), (CONNECTION + 1, of_payments)] {
        let mut db = after_sync(parts(12), vec![total(13)]);
        note(&mut db, -20_000, connection);
        assert_eq!(left(&db), [(TOTAL, expected)]);
    }
}

/// Brings `entries` from a file into the account; the import.
fn import_recorded(db: &mut Database, account: u64, entries: Vec<Transaction>) -> u64 {
    let of_file = |mut tx: Transaction| {
        tx.provenance.source = TransactionSource::FileImport(ImportFormat::Camt);
        tx
    };
    let file =
        ParsedStatement { transactions: entries.into_iter().map(of_file).collect(), ..ParsedStatement::default() };
    let record = crate::ImportRecord { file_name: "camt.xml".into(), format: ImportFormat::Camt, profile: None };
    let parts = [crate::ImportPart { position: 0, statement: &file, account_id: account }];
    db.import_file(&record, &parts, &crate::DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0)).batch.unwrap()
}

/// How many entries of a file stay when its import is removed, after the user
/// deleted the bank's bookings of the amounts `deleted`.
fn kept_by_removal(file: Vec<Transaction>, bank: Vec<Transaction>, deleted: &[i64]) -> usize {
    let (mut db, account) = setup();
    let entries = file.len();
    db.apply_sync_batch(batch(account, bank)).unwrap();
    let import = import_recorded(&mut db, account, file);
    let from_bank = |tx: &&Transaction| matches!(tx.provenance.source, TransactionSource::BankSync { .. });
    let ids = db.transactions.iter().filter(from_bank).filter(|tx| deleted.contains(&tx.amount.minor()));
    let ids: HashSet<u64> = ids.map(|tx| tx.id).collect();
    assert_eq!(ids.len(), deleted.len());
    db.remove_transactions(&ids).unwrap();
    let removal = db.remove_import(import).unwrap().unwrap();
    assert_eq!(removal.bank_copy_deleted.len() + removal.removed.len(), entries);
    removal.bank_copy_deleted.len()
}

/// The user deleted the bank's total for the payments of a file: no sync
/// brings it back, so they are the only copy.
#[test]
fn the_payments_of_a_deleted_total_stay_when_their_import_is_removed() {
    let bank = |on| vec![total(on), booked("Miete", -90_000, day(12), None)];
    assert_eq!(kept_by_removal(parts(12), bank(12), &[TOTAL]), 3);
    assert_eq!(kept_by_removal(parts(1), bank(15), &[TOTAL]), 3, "two weeks");
    assert_eq!(kept_by_removal(parts(1), bank(16), &[TOTAL]), 0);
    assert_eq!(kept_by_removal(parts(12), bank(12), &[]), 0, "the bank's is there");
    assert_eq!(kept_by_removal(parts(12), bank(12), &[-90_000]), 0, "another booking");
    // Nor any entries that happen to add up to it.
    let others = changed(parts(12), |_, tx| tx.provenance.bank_ref = None);
    assert_eq!(kept_by_removal(others, bank(12), &[TOTAL]), 0);
    // One payment short: they may be its.
    let mut rest = parts(12);
    rest.pop();
    assert_eq!(kept_by_removal(rest, bank(12), &[TOTAL]), 2);
}

/// A total deleted in another account is none of these payments'.
#[test]
fn the_payments_of_another_account_do_not_stay() {
    for (in_this, kept) in [(true, 3), (false, 0)] {
        let (mut db, account) = setup();
        let other = db.add_account("Bank", "Other".into(), crate::AccountType::Checking, eur(0));
        let import = import_recorded(&mut db, account, parts(12));
        db.dismissed_bookings.push(crate::DismissedBooking {
            account_id: if in_this { account } else { other },
            booking_date: day(12),
            amount: eur(TOTAL),
            booked: true,
            bank_ref: None,
            fingerprint: None,
            source: TransactionSource::BankSync { connection_id: CONNECTION },
            cross_keys: Vec::new(),
        });
        assert_eq!(db.import_removal(import).unwrap().bank_copy_deleted.len(), kept);
    }
}

/// The other way round, as far as Kontofux numbered the payments.
#[test]
fn the_total_of_deleted_payments_stays_when_its_import_is_removed() {
    let bank = || [parts(12), vec![booked("Miete", -90_000, day(12), None)]].concat();
    let file = |on| vec![total(on), booked("Strom", -45_000, day(12), None)];
    assert_eq!(kept_by_removal(file(12), bank(), &AMOUNTS), 1);
    assert_eq!(kept_by_removal(file(26), bank(), &AMOUNTS), 1, "two weeks");
    assert_eq!(kept_by_removal(file(27), bank(), &AMOUNTS), 0);
    assert_eq!(kept_by_removal(file(12), bank(), &AMOUNTS[1..]), 1, "two of them are gone");
    assert_eq!(kept_by_removal(file(12), bank(), &[]), 0, "the bank's are there");
    assert_eq!(kept_by_removal(file(12), bank(), &[-90_000]), 0, "another booking");
    // A known limit: nothing says any more that they were of one booking.
    let referenced = changed(bank(), |i, tx| {
        tx.provenance.bank_ref = Some(format!("P{i}"));
        tx.extras = tx.extras.edit().text(keys::BOOKING_REFERENCE, "B1").clone().build();
    });
    assert_eq!(kept_by_removal(file(12), referenced, &AMOUNTS), 0);
}

/// Only booked payments of the bank's: another file can be imported again, and
/// a pending entry comes once it is booked.
#[test]
fn a_total_does_not_stay_for_other_deleted_payments() {
    let bank = TransactionSource::BankSync { connection_id: CONNECTION };
    let file = TransactionSource::FileImport(ImportFormat::Mt940);
    for (source, booked, kept) in [(bank, true, 1), (bank, false, 0), (file, true, 0)] {
        let (mut db, account) = setup();
        let import = import_recorded(&mut db, account, vec![total(12)]);
        for (amount, index) in AMOUNTS.iter().zip(0..) {
            db.dismissed_bookings.push(crate::DismissedBooking {
                account_id: account,
                booking_date: day(12),
                amount: eur(*amount),
                booked,
                bank_ref: Some(format!("B1#{index}")),
                fingerprint: None,
                source,
                cross_keys: Vec::new(),
            });
        }
        assert_eq!(db.import_removal(import).unwrap().bank_copy_deleted.len(), kept);
    }
}

/// A payment that may be another booking of its own amount is marked for that
/// one; so is every transaction that is no payment of a booking.
#[test]
fn what_looks_like_a_single_booking_names_none() {
    let same = |on| booked("Somebody", -10_000, day(on), None);
    let valued = Transaction { value_date: Some(day(12)), ..same(17) };
    let cases = [
        (same(15), PossibleDuplicateOf::Booking),
        (same(16), PossibleDuplicateOf::Gone),
        (valued, PossibleDuplicateOf::Booking),
    ];
    for (single, expected) in cases {
        in_either_order(&[single, total(12)], &parts(12), |mut db| {
            db.remove_transaction(id_of(&db, TOTAL)).unwrap();
            let payment = db.transactions.iter().find(|tx| tx.counterparty == "Payee 0").unwrap();
            assert_eq!(db.possible_duplicate_of(payment), Some(expected));
        });
    }
    // Dated earlier itself, and valued on the other's day; one of its own
    // source is none.
    let earlier = changed(parts(12), |_, tx| tx.value_date = Some(day(17)));
    in_either_order(&[same(17), total(12)], &earlier, |mut db| {
        db.remove_transaction(id_of(&db, TOTAL)).unwrap();
        let payment = db.transactions.iter().find(|tx| tx.counterparty == "Payee 0").unwrap();
        assert_eq!(db.possible_duplicate_of(payment), Some(PossibleDuplicateOf::Booking));
    });
    in_either_order(&[total(12)], &[parts(12), vec![same(12)]].concat(), |mut db| {
        db.remove_transaction(id_of(&db, TOTAL)).unwrap();
        let payment = db.transactions.iter().find(|tx| tx.counterparty == "Payee 0").unwrap();
        assert_eq!(db.possible_duplicate_of(payment), Some(PossibleDuplicateOf::Gone));
    });
}

/// Any other transaction is there twice while a booked one from another
/// source looks the same, also if one of them was moved to another account.
#[test]
fn a_marked_booking_is_there_twice_while_another_looks_the_same() {
    use PossibleDuplicateOf::{Booking, Gone};
    let (mut db, account) = setup();
    import_as(&mut db, account, ImportFormat::Camt, vec![booked("Shop", -500, day(12), None)]);
    db.apply_sync_batch(batch(account, vec![booked("SHOP 12", -500, day(14), None)])).unwrap();
    let (filed, synced) = (find(&db, "Shop")[0].id, find(&db, "SHOP 12")[0].id);
    let version = |db: &Database| db.possible_duplicate_of(db.transaction(synced).unwrap());
    assert_eq!(db.possible_duplicate_of(db.transaction(filed).unwrap()), None, "not marked");
    assert_eq!(version(&db), Some(Booking));
    let other = db.add_account("Bank", "Other".into(), crate::AccountType::Checking, eur(0));
    for moved in [filed, synced] {
        let mut db = db.clone();
        db.transaction_mut(moved).unwrap().account_id = other;
        assert_eq!(version(&db), Some(Booking));
    }
    let gone: [&dyn Fn(&mut Transaction); 3] = [
        &|tx| (tx.account_id, tx.provenance.origin_account_id) = (other, Some(other)),
        &|tx| tx.status = BookingStatus::Pending,
        &|tx| tx.amount = eur(-501),
    ];
    for change in gone {
        let mut db = db.clone();
        change(db.transaction_mut(filed).unwrap());
        assert_eq!(version(&db), Some(Gone));
    }
    db.remove_transaction(filed).unwrap();
    assert_eq!(version(&db), Some(Gone));
}

/// Payments from the total's own source are another booking's.
#[test]
fn a_marked_total_names_no_payments_of_its_own_source() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, [parts(12), vec![total(12)]].concat())).unwrap();
    let id = id_of(&db, TOTAL);
    db.transaction_mut(id).unwrap().extras = BankExtras::builder().mark(keys::POSSIBLE_DUPLICATE, true).clone().build();
    assert_eq!(db.possible_duplicate_of(db.transaction(id).unwrap()), Some(PossibleDuplicateOf::Gone));
}

/// An entry made by hand is no other source for what the bank sent, as in a
/// sync, but for what a file brought.
#[test]
fn a_total_made_by_hand_is_one_for_a_file_only() {
    let version = |source| {
        let (mut db, account) = setup();
        db.add_transaction(account, total(12)).unwrap();
        for (amount, index) in AMOUNTS.iter().zip(0..) {
            let id = db.add_transaction(account, booked("Payee", *amount, day(12), None)).unwrap();
            let tx = db.transaction_mut(id).unwrap();
            tx.provenance.source = source;
            tx.provenance.bank_ref = Some(format!("B1#{index}"));
            tx.extras = BankExtras::builder().mark(keys::POSSIBLE_DUPLICATE, true).clone().build();
        }
        db.possible_duplicate_of(db.transaction(id_of(&db, -10_000)).unwrap())
    };
    let total = PossibleDuplicateOf::Total { amount: eur(TOTAL), day: day(12), whole: true };
    assert_eq!(version(TransactionSource::FileImport(ImportFormat::Camt)), Some(total));
    assert_eq!(version(TransactionSource::BankSync { connection_id: CONNECTION }), Some(PossibleDuplicateOf::Gone));
}

/// A payment marked because the account has the total stands for no other one
/// of its amount: the user may delete it for the total.
#[test]
fn a_marked_payment_stands_for_no_other_one() {
    let (mut db, account) = setup();
    let read = |mut entries: Vec<Transaction>| {
        entries.push(total(12));
        let mut sync = batch(account, entries);
        (sync.transactions.as_mut().unwrap().from, sync.transactions.as_mut().unwrap().to) = (day(1), day(20));
        sync
    };
    db.apply_sync_batch(read(Vec::new())).unwrap();
    import_as(&mut db, account, ImportFormat::Camt, parts(12));

    let later = Transaction { purpose: "Nachzahlung".into(), ..booked("Payee 0", AMOUNTS[0], day(14), Some("B9")) };
    let summary = db.apply_sync_batch(read(vec![later])).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
}
