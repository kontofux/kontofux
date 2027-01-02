//! Payments of one amount to one payee every day or two, in a statement file
//! and at the bank: as many are left out as the account has, and no more.

use super::*;
use crate::import::DuplicateDecisions;
use crate::{ImportFormat, ImportPart, ImportRecord};

const BAKERY: &str = "BACKEREI SCHMIDT 12 BERLIN";

/// What the file says of a payment at the bakery.
fn filed(on: u32) -> Transaction {
    booked("Backerei Schmidt", -290, day(on), None)
}

/// What the bank says of one: other texts, and a reference of its own.
fn at_bank(on: u32, reference: &str) -> Transaction {
    Transaction { purpose: "KARTENZAHLUNG".into(), ..booked(BAKERY, -290, day(on), Some(reference)) }
}

/// One payment at the bank on each of `days`.
fn all_at_bank(days: &[u32]) -> Vec<Transaction> {
    days.iter().enumerate().map(|(n, &on)| at_bank(on, &format!("B{n}"))).collect()
}

/// Brings `entries` from a file into the account; the import.
fn import(db: &mut Database, account: u64, entries: &[Transaction]) -> crate::ImportOutcome {
    let source = TransactionSource::FileImport(ImportFormat::Csv);
    let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
    let of_file = |tx: &Transaction| Transaction { provenance: provenance.clone(), ..tx.clone() };
    let file = ParsedStatement { transactions: entries.iter().map(of_file).collect(), ..ParsedStatement::default() };
    let record = ImportRecord { file_name: "bookings.csv".into(), format: ImportFormat::Csv, profile: None };
    let part = ImportPart { position: 0, statement: &file, account_id: account };
    db.import_file(&record, &[part], &DuplicateDecisions::default(), IMPORT_DAY, Timestamp(0))
}

/// What the bank reports of the 1st to the 25th.
fn report(account: u64, entries: Vec<Transaction>) -> SyncBatch {
    let mut batch = batch(account, entries);
    batch.fetched_on = day(25);
    let transactions = batch.transactions.as_mut().unwrap();
    (transactions.from, transactions.to) = (day(1), day(25));
    batch
}

/// How many entries of a first sync after the import of `file` are left out,
/// and how many stored and marked.
fn outcome(file: &[Transaction], bank: Vec<Transaction>) -> (usize, usize) {
    outcome_with(file, bank, |_, _| ())
}

fn outcome_with(
    file: &[Transaction],
    bank: Vec<Transaction>,
    change: impl FnOnce(&mut Database, &mut SyncBatch),
) -> (usize, usize) {
    let (mut db, account) = setup();
    import(&mut db, account, file);
    let before = db.transactions.len();
    let mut sync = report(account, bank);
    change(&mut db, &mut sync);
    let summary = db.apply_sync_batch(sync).unwrap();
    assert_eq!(db.transactions.len(), before + summary.new_transactions);
    (summary.matched_elsewhere.count, summary.possible_duplicates)
}

#[test]
fn as_many_at_the_bank_as_in_the_file_are_left_out() {
    let daily = [5, 6, 7, 8, 9];
    for (what, in_file, at_the_bank) in [
        ("every day", &daily[..], &daily[..]),
        ("a day later at the bank", &[5, 6, 7], &[6, 7, 8]),
        ("the weekend on Monday", &[7, 8, 9, 10, 11], &[7, 8, 11, 11, 11]),
        ("two on a day", &[7, 7], &[7, 7]),
        ("two on a day, another day later", &[7, 7, 8], &[7, 8, 8]),
        ("every other day", &[5, 7, 9, 11], &[5, 7, 9, 11]),
    ] {
        let file: Vec<Transaction> = in_file.iter().map(|&on| filed(on)).collect();
        assert_eq!(outcome(&file, all_at_bank(at_the_bank)), (at_the_bank.len(), 0), "{what}");
    }
}

/// Booked a day later over more days than are near each other: those of a day
/// are paired first, so the first of the file and the last of the bank aren't.
/// Only what is near them is kept, however long the row is.
#[test]
fn of_a_long_row_a_day_apart_only_the_ends_are_kept() {
    for (last, left_out) in [(9, 1), (16, 8)] {
        let file: Vec<Transaction> = (5..=last).map(filed).collect();
        let bank: Vec<u32> = (6..=last + 1).collect();
        assert_eq!(outcome(&file, all_at_bank(&bank)), (left_out, 4));
    }
}

/// What the bank has more of stays and is marked, whichever that is.
#[test]
fn of_more_at_the_bank_the_surplus_is_kept_and_marked() {
    for (in_file, at_the_bank) in
        [(&[5, 6][..], &[5, 6, 7][..]), (&[6, 7], &[5, 6, 7]), (&[5, 7], &[5, 6, 7]), (&[7], &[7, 7, 7])]
    {
        let file: Vec<Transaction> = in_file.iter().map(|&on| filed(on)).collect();
        let surplus = at_the_bank.len() - in_file.len();
        assert_eq!(outcome(&file, all_at_bank(at_the_bank)), (in_file.len(), surplus), "{in_file:?}");
    }
}

/// The bank reported all days around a booking it doesn't have: which of the
/// file's it lacks isn't clear, so nothing near that one is left out.
#[test]
fn of_more_in_the_file_all_near_the_one_left_over_are_kept() {
    let file = [5, 6, 7, 15, 16].map(filed);
    assert_eq!(outcome(&file, all_at_bank(&[5, 7, 15, 16])), (2, 2));
}

/// The same file again brings nothing, and neither does a sync after it. A
/// payment that is new is new.
#[test]
fn a_file_twice_and_syncs_after_it_store_each_payment_once() {
    let (mut db, account) = setup();
    let file = [5, 6, 7].map(filed);
    assert_eq!(import(&mut db, account, &file).summaries[0].imported, 3);
    let again = &import(&mut db, account, &file).summaries[0];
    assert_eq!((again.imported, again.skipped_duplicates), (0, 3));

    let mut bank = all_at_bank(&[6, 7, 8]);
    for _ in 0..2 {
        db.apply_sync_batch(report(account, bank.clone())).unwrap();
        let bakery = of_account(&db, account);
        assert_eq!(bakery.len(), 3);
        assert!(bakery.iter().all(|tx| tx.counterparty == "Backerei Schmidt"));
        assert!(bakery.iter().all(|tx| tx.extras.text(keys::ALSO_REPORTED_AS).is_some()), "each stands for one");
    }

    // One of the bank's more, in the middle of them: that one is new.
    bank.insert(1, at_bank(7, "NEW"));
    let summary = db.apply_sync_batch(report(account, bank.clone())).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates), (1, 3));
    assert_eq!(find(&db, BAKERY).len(), 1);
    assert_eq!(find(&db, BAKERY)[0].provenance.bank_ref.as_deref(), Some("NEW"));

    // And the file once more.
    assert_eq!(import(&mut db, account, &file).summaries[0].imported, 0);
    assert_eq!(db.apply_sync_batch(report(account, bank)).unwrap().new_transactions, 0);
    assert_eq!(of_account(&db, account).len(), 4);
}

/// The other way round: two from the bank, and three in a file.
#[test]
fn a_file_with_one_more_than_the_account_has_brings_that_one() {
    let (mut db, account) = setup();
    db.apply_sync_batch(report(account, all_at_bank(&[5, 6]))).unwrap();
    let summary = import(&mut db, account, &[5, 6, 7].map(filed));

    // Nobody decided about the two it may have: they are there and marked.
    assert_eq!((summary.summaries[0].imported, summary.summaries[0].possible_duplicates), (3, 2));
    let marked: Vec<u32> = find(&db, "Backerei Schmidt")
        .iter()
        .filter(|tx| tx.extras.has(keys::POSSIBLE_DUPLICATE))
        .map(|tx| tx.booking_date.day())
        .collect();
    assert_eq!(marked, [5, 6]);
    let again = import(&mut db, account, &[5, 6, 7].map(filed));
    assert_eq!(again.summaries[0].imported, 0);
}

/// Whatever makes it unsure that the bank's entry is one of the file's.
#[test]
fn in_doubt_equal_payments_are_kept_and_marked() {
    let file = || [5, 6, 7].map(filed);
    let bank = || all_at_bank(&[5, 6, 7]);
    let with = |entry: Transaction| [bank(), vec![entry]].concat();
    let none_left_out = |what: &str, (left_out, _): (usize, usize)| assert_eq!(left_out, 0, "{what}");

    let other = |name: &str| Transaction { counterparty: name.into(), ..at_bank(6, "X") };
    none_left_out("another payee at the bank", outcome(&file(), with(other("KIOSK AM PARK"))));
    none_left_out("another branch", outcome(&file(), with(other("BACKEREI SCHMIDT 2 BERLIN"))));
    none_left_out("one the bank doesn't name", outcome(&file(), with(other(" "))));
    let announced = Transaction { status: BookingStatus::Pending, ..at_bank(6, "X") };
    none_left_out("one that is announced", outcome(&file(), with(announced)));
    let nobody = |entry: Transaction| Transaction { counterparty: String::new(), ..entry };
    none_left_out("none named by the bank", outcome(&file(), bank().into_iter().map(nobody).collect()));

    let mut kiosk = file().to_vec();
    kiosk.push(booked("Kiosk am Park", -290, day(6), None));
    none_left_out("another payee in the file", outcome(&kiosk, bank()));
    none_left_out("the same, as many at the bank", outcome(&kiosk, with(at_bank(6, "X"))));

    none_left_out(
        "a report cut short",
        outcome_with(&file(), bank(), |_, sync| sync.transactions.as_mut().unwrap().complete = false),
    );
    none_left_out(
        "an entry that can't be read",
        outcome_with(&file(), bank(), |_, sync| sync.transactions.as_mut().unwrap().unreadable = true),
    );
}

/// The days around a booking that weren't read may hold its copy.
#[test]
fn near_the_first_and_last_day_read_equal_payments_are_kept() {
    let file = [5, 6, 7].map(filed);
    for (from, to, left_out) in [(2, 10, 3), (3, 10, 2), (4, 10, 1), (5, 10, 0), (2, 9, 2), (2, 8, 1), (2, 7, 0)] {
        let did = outcome_with(&file, all_at_bank(&[5, 6, 7]), |_, sync| {
            let read = sync.transactions.as_mut().unwrap();
            (read.from, read.to) = (day(from), day(to));
            sync.fetched_on = day(to);
        });
        assert_eq!(did, (left_out, 3 - left_out), "the {from}th to the {to}th");
    }
}

/// A booking in another account by now isn't in this one.
#[test]
fn a_booking_moved_away_stands_for_none_of_the_equal_payments() {
    let did = outcome_with(&[5, 6, 7].map(filed), all_at_bank(&[5, 6, 7]), |db, _| {
        let other = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
        db.transactions.make_mut(1).account_id = other;
    });
    assert_eq!(did, (0, 3), "its copy is among the others");
}

/// Near an entry the account has from the bank already, a booking of the file
/// may be the copy of that one.
#[test]
fn beside_a_payment_known_already_equal_ones_are_kept() {
    let (mut db, account) = setup();
    db.apply_sync_batch(report(account, vec![at_bank(6, "B1")])).unwrap();
    import(&mut db, account, &[5, 6, 7].map(filed));

    let summary = db.apply_sync_batch(report(account, all_at_bank(&[5, 6, 7]))).unwrap();

    assert_eq!((summary.duplicates, summary.matched_elsewhere.count, summary.possible_duplicates), (1, 0, 2));

    // The file's only one may be the copy of the one the bank has sent.
    let (mut db, account) = setup();
    db.apply_sync_batch(report(account, vec![at_bank(6, "B0")])).unwrap();
    import(&mut db, account, &[filed(6)]);
    let summary = db.apply_sync_batch(report(account, all_at_bank(&[6, 7]))).unwrap();
    assert_eq!((summary.duplicates, summary.matched_elsewhere.count, summary.possible_duplicates), (1, 0, 1));
}

/// A table without names: only the day says which is which, and only for
/// one payment of its day.
#[test]
fn a_file_that_names_nobody_only_marks_days_apart() {
    let unnamed = |on| Transaction { counterparty: String::new(), ..filed(on) };
    assert_eq!(outcome(&[5, 6, 7].map(unnamed), all_at_bank(&[5, 6, 7])), (3, 0), "the same days");
    let (left_out, marked) = outcome(&[5, 6, 7].map(unnamed), all_at_bank(&[6, 7, 8]));
    assert_eq!((left_out, marked), (0, 3), "a day later");
}

/// After a switch, one from before the overlap may be the earlier source's
/// copy.
#[test]
fn an_entry_left_out_before_a_switch_keeps_its_neighbours() {
    for (at_the_bank, left_out) in [(&[11, 12, 13][..], 3), (&[10, 11, 12, 13], 0)] {
        let (mut db, account) = setup();
        let mut first = batch(account, [11, 12, 13].map(filed).to_vec());
        first.transactions.as_mut().unwrap().to = day(20);
        db.apply_sync_batch(first).unwrap();
        let kind = db.bank_connection(CONNECTION).unwrap().kind.clone();
        let second = db.add_bank_connection("Aggregator".into(), kind, BackendId::new("fake").unwrap(), None);
        let remote = BankAccount { backend_ref: Some("x".into()), currency: Some(Currency::EUR), ..Default::default() };
        db.switch_account_source(account, second, &remote, crate::SwitchStart::Continue).unwrap();
        let sync = SyncBatch { connection_id: second, ..report(account, all_at_bank(at_the_bank)) };

        let summary = db.apply_sync_batch(sync).unwrap();

        assert_eq!(summary.matched_elsewhere.count, left_out, "{at_the_bank:?}");
    }
}

/// Dozens of one amount within a week are no habit: marked, and no time is
/// spent on them.
#[test]
fn more_than_a_week_can_hold_are_kept() {
    for (count, left_out) in [(64, 64), (65, 0)] {
        let file = vec![filed(10); count];
        let bank = all_at_bank(&vec![10; count]);
        assert_eq!(outcome(&file, bank), (left_out, count - left_out));
    }
}

/// A copy that stands for another booking the same connection reported isn't
/// there twice: deleting it, or the one the bank has more, would lose one.
#[test]
fn nothing_is_to_be_deleted_for_a_booking_that_stands_for_another() {
    use crate::PossibleDuplicateOf::{Booking, BothReported};
    let (mut db, account) = setup();
    import(&mut db, account, &[filed(5), filed(6)]);
    let summary = db.apply_sync_batch(report(account, all_at_bank(&[5, 6, 7]))).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (2, 1));
    let version = |db: &Database| {
        let marked = db.transactions.iter().filter_map(|tx| db.possible_duplicate_of(tx));
        marked.collect::<Vec<_>>()
    };
    assert_eq!(version(&db), [BothReported]);

    // Nor the other way round, where the marked one stands for another.
    let mut all_marked = db.clone();
    for tx in of_account(&db, account) {
        let edited = tx.extras.edit().mark(keys::POSSIBLE_DUPLICATE, true).clone().build();
        all_marked.transaction_mut(tx.id).unwrap().extras = edited;
    }
    assert_eq!(version(&all_marked), [BothReported; 3]);

    // Another connection's note says nothing about this one's bookings.
    for tx in of_account(&db.clone(), account) {
        if let Some(noted) = tx.extras.text(keys::ALSO_REPORTED_AS) {
            let other = noted.replacen(&CONNECTION.to_string(), "9", 1);
            let edited = tx.extras.edit().text(keys::ALSO_REPORTED_AS, other.as_str()).clone().build();
            db.transaction_mut(tx.id).unwrap().extras = edited;
        }
    }
    assert_eq!(version(&db), [Booking]);
}

/// Files and reports of any mix of payments: however they are paired, the
/// account has as many of each amount, and to each payee, as the bank; what
/// may be there twice is marked; a later sync changes nothing; and removing
/// the import leaves what the bank reported.
#[test]
fn no_payment_of_the_bank_is_ever_lost() {
    const PAYEES: [(&str, &str); 4] =
        [("Backerei Schmidt", BAKERY), ("Kiosk am Park", "KIOSK AM PARK"), ("Stadtbus", "STADTBUS 7"), ("", "")];
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    let (mut left_out, mut kept, mut deleted, mut advised) = (0, 0, 0, 0);
    for round in 0..3_000 {
        let (mut file, mut second, mut bank) = (Vec::new(), Vec::new(), Vec::new());
        // Half of the rounds of one payee, so that there is much to pair.
        let payees = if next(2) == 0 { 1 } else { PAYEES.len() as u64 };
        for n in 0..1 + next(14) {
            let (in_file, at_the_bank) = PAYEES[next(payees) as usize];
            let (amount, on) = (-100 - next(2) as i64, 4 + next(18) as u32);
            // Which payment it is, where only the test looks.
            let numbered = |tx| Transaction { primanota_number: Some(n.to_string()), ..tx };
            let filed = next(10) > 0;
            if filed {
                file.push(numbered(booked(in_file, amount, day(on), None)));
            }
            // In every other round another file has some of the same payments.
            if round % 2 == 1 && next(3) == 0 {
                let again = booked(in_file, amount, day(on + next(2) as u32), None);
                second.push(numbered(Transaction { purpose: format!("Girocard {n}"), ..again }));
            }
            if next(10) > 0 {
                let on = on + [0, 0, 1, 3, 4][next(5) as usize];
                let entry =
                    Transaction { purpose: "KARTENZAHLUNG".into(), ..booked(at_the_bank, amount, day(on), None) };
                let status = if next(20) == 0 { BookingStatus::Pending } else { BookingStatus::Booked };
                let mut entry = Transaction { status, ..entry };
                entry.provenance.bank_ref = (next(3) > 0).then(|| format!("B{n}"));
                bank.push(entry);
            }
        }
        let (mut db, account) = setup();
        let batch = import(&mut db, account, &file).batch;
        let format = [ImportFormat::Camt, ImportFormat::Csv][next(2) as usize];
        import_again(&mut db, account, format, &second, next(2) == 0);

        let summary = db.apply_sync_batch(report(account, bank.clone())).unwrap();

        left_out += summary.matched_elsewhere.count;
        kept += summary.possible_duplicates;
        let case = || format!("round {round}: {file:#?}\n{second:#?}\n{bank:#?}");
        let count = |db: &Database, matches: &dyn Fn(&Transaction) -> bool| {
            of_account(db, account).into_iter().filter(|tx| matches(tx)).count()
        };
        let booked = |entry: &&Transaction| entry.status.is_booked();
        let all_there = |db: &Database| {
            for amount in [-100, -101] {
                let of_amount = |tx: &Transaction| tx.amount == eur(amount);
                assert!(count(db, &of_amount) >= bank.iter().filter(|tx| of_amount(tx)).count(), "{}", case());
                // Who isn't named may be anybody.
                let unnamed = count(db, &|tx| of_amount(tx) && tx.counterparty.is_empty());
                for (in_file, at_the_bank) in &PAYEES[..3] {
                    let theirs = |tx: &Transaction| {
                        of_amount(tx) && (tx.counterparty == *in_file || tx.counterparty == *at_the_bank)
                    };
                    let reported = bank.iter().filter(booked).filter(|tx| theirs(tx)).count();
                    assert!(count(db, &theirs) + unnamed >= reported, "{}", case());
                }
            }
        };
        all_there(&db);
        for tx in of_account(&db, account) {
            let from_bank = matches!(tx.provenance.source, TransactionSource::BankSync { .. });
            let near =
                |one: &&Transaction| one.amount == tx.amount && one.booking_date.days_until(tx.booking_date).abs() <= 3;
            if from_bank && !tx.extras.has(keys::POSSIBLE_DUPLICATE) {
                // Near bookings that other entries are: recognised by their
                // texts, or there are more at the bank.
                let others = file.iter().chain(&second).filter(near).count();
                let stood_for = of_account(&db, account)
                    .into_iter()
                    .filter(|one| near(one) && one.extras.text(keys::ALSO_REPORTED_AS).is_some())
                    .count();
                assert!(others <= stood_for, "unmarked: {tx:?} in {}", case());
            }
        }

        let before = db.transactions.len();
        let again = db.apply_sync_batch(report(account, bank.clone())).unwrap();
        assert_eq!((again.new_transactions, db.transactions.len()), (0, before), "{}", case());
        // The user follows the advice at each marked booking of the bank, and
        // deletes that or the file's, which then is the copy of this one only.
        // (A pending one comes again once it is booked.)
        let mut tidy = db.clone();
        let mut copies: HashSet<u64> = HashSet::new();
        for id in of_account(&db, account).into_iter().map(|tx| tx.id) {
            let Some(tx) = tidy.transaction(id) else { continue };
            let from_bank = matches!(tx.provenance.source, TransactionSource::BankSync { .. });
            if !from_bank
                || !tx.status.is_booked()
                || tidy.possible_duplicate_of(tx) != Some(crate::PossibleDuplicateOf::Booking)
            {
                continue;
            }
            let payee = |tx: &Transaction| {
                PAYEES.iter().position(|(file, bank)| tx.counterparty == *file || tx.counterparty == *bank)
            };
            let looks_the_same = |one: &&Transaction| {
                matches!(one.provenance.source, TransactionSource::FileImport(_))
                    && one.amount == tx.amount
                    && one.booking_date.days_until(tx.booking_date).abs() <= 3
                    && payee(one) == payee(tx)
                    && one.extras.text(keys::ALSO_REPORTED_AS).is_none()
                    && !copies.contains(&one.id)
            };
            let Some(copy) = of_account(&tidy, account).into_iter().find(looks_the_same).map(|one| one.id) else {
                continue;
            };
            advised += 1;
            if next(2) == 0 {
                tidy.remove_transaction(copy).unwrap();
            } else {
                copies.insert(copy);
                tidy.remove_transaction(id).unwrap();
            }
        }
        all_there(&tidy);
        tidy.apply_sync_batch(report(account, bank.clone())).unwrap();
        all_there(&tidy);
        if let Some(batch) = batch.filter(|_| second.is_empty()) {
            tidy.remove_import(batch).unwrap().unwrap();
            all_there(&tidy);
        }

        // The user deletes what the second file brought of payments the first
        // one has, and synchronizes again.
        let is_of = |file: &[Transaction], tx: &Transaction| {
            file.iter().any(|one| one.primanota_number == tx.primanota_number && one.purpose == tx.purpose)
        };
        let of_first = |tx: &Transaction| file.iter().any(|one| one.primanota_number == tx.primanota_number);
        let twice = of_account(&db, account).into_iter().filter(|tx| is_of(&second, tx) && of_first(tx));
        let twice: HashSet<u64> = twice.map(|tx| tx.id).collect();
        deleted += twice.len();
        db.remove_transactions(&twice).unwrap();
        db.apply_sync_batch(report(account, bank.clone())).unwrap();
        all_there(&db);
        if let Some(batch) = batch.filter(|_| second.is_empty()) {
            db.remove_import(batch).unwrap().unwrap();
            all_there(&db);
        }
    }
    let counts = [left_out, kept, deleted, advised];
    assert!(left_out > 2_000 && kept > 2_000 && deleted > 1_000 && advised > 1_000, "all happen: {counts:?}");
}

/// Brings `entries` from a file of `format` into the account, each of them
/// whatever it looks like (`on_purpose`: as the user's choice, so unmarked).
fn import_again(db: &mut Database, account: u64, format: ImportFormat, entries: &[Transaction], on_purpose: bool) {
    let source = TransactionSource::FileImport(format);
    let provenance = TransactionProvenance { source, ..TransactionProvenance::default() };
    let of_file = |tx: &Transaction| Transaction { provenance: provenance.clone(), ..tx.clone() };
    let file = ParsedStatement { transactions: entries.iter().map(of_file).collect(), ..ParsedStatement::default() };
    let record = ImportRecord { file_name: "again".into(), format, profile: None };
    let parts = [ImportPart { position: 0, statement: &file, account_id: account }];
    let mut decisions = DuplicateDecisions::default();
    if on_purpose {
        let found = db.clone().import_file(&record, &parts, &decisions, IMPORT_DAY, Timestamp(0));
        for pair in &found.possible_duplicates {
            decisions.decide(pair, crate::import::DuplicateDecision::Import);
        }
    }
    db.import_file(&record, &parts, &decisions, IMPORT_DAY, Timestamp(0));
}

/// A payment the account has from two files is one payment: the second of
/// them stands for no other one at the bank. Else it would be lost once the
/// user deletes the duplicate.
#[test]
fn a_duplicate_from_a_second_file_stands_for_no_payment() {
    let again = |on| Transaction { purpose: "Girocard Filiale 12".into(), ..filed(on) };
    let bank = || report(0, all_at_bank(&[5, 6, 8]));
    for format in [ImportFormat::Camt, ImportFormat::Csv] {
        for on_purpose in [false, true] {
            let (mut db, account) = setup();
            import(&mut db, account, &[filed(5), filed(6)]);
            import_again(&mut db, account, format, &[again(6)], on_purpose);
            let duplicate = db.transactions.iter().find(|tx| tx.purpose == again(6).purpose).unwrap();
            // Nobody is asked about two files of one format.
            let marked = !on_purpose && format != ImportFormat::Csv;
            assert_eq!(duplicate.extras.has(keys::POSSIBLE_DUPLICATE), marked);
            let duplicate = duplicate.id;

            let sync = || SyncBatch { account_id: account, ..bank() };
            let summary = db.apply_sync_batch(sync()).unwrap();
            let counts = (summary.matched_elsewhere.count, summary.possible_duplicates);
            assert_eq!(counts, (0, 3), "{format:?}, {on_purpose}");
            db.remove_transaction(duplicate).unwrap();
            db.apply_sync_batch(sync()).unwrap();
            assert_eq!(find(&db, BAKERY).len(), 3, "{format:?}, {on_purpose}");
        }
    }
}

/// The same for a single payment, whose other version is known by now.
#[test]
fn a_duplicate_of_a_known_payment_stands_for_no_other() {
    let (mut db, account) = setup();
    import(&mut db, account, &[filed(6)]);
    db.apply_sync_batch(report(account, all_at_bank(&[9]))).unwrap();
    assert!(find(&db, BAKERY).is_empty(), "left out");
    import_again(&mut db, account, ImportFormat::Camt, &[Transaction { purpose: "Girocard".into(), ..filed(5) }], true);

    let bank = vec![at_bank(9, "B0"), at_bank(4, "B1")];
    let summary = db.apply_sync_batch(report(account, bank)).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (0, 1));
}

/// Two files of one bank that follow each other have different payments, but
/// nothing says so where one day's look like the next one's: those around the
/// turn are marked, all others are left out.
#[test]
fn files_that_follow_each_other_are_matched_but_for_the_turn() {
    let (mut db, account) = setup();
    let days = |from, to| (from..=to).map(filed).collect::<Vec<_>>();
    import(&mut db, account, &days(4, 12));
    import(&mut db, account, &days(13, 22));
    let bank = all_at_bank(&(4..=22).collect::<Vec<_>>());
    let summary = db.apply_sync_batch(report(account, bank)).unwrap();
    let marked: Vec<u32> = find(&db, BAKERY).iter().map(|tx| tx.booking_date.day()).collect();
    assert_eq!(marked, (7..=18).collect::<Vec<_>>());
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (7, 12));

    // Once a week, none is near another.
    let (mut db, account) = setup();
    import(&mut db, account, &[filed(5), filed(12)]);
    import(&mut db, account, &[filed(16), filed(20)]);
    let summary = db.apply_sync_batch(report(account, all_at_bank(&[5, 12, 16, 20]))).unwrap();
    assert_eq!((summary.matched_elsewhere.count, summary.possible_duplicates), (4, 0));
}

/// The first sync of a history of 20,000 entries after the import of its
/// file: of an amount each, and of few amounts. Run with `cargo test --release
/// -p kontofux-core a_long_history_of_equal -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn a_long_history_of_equal_payments_is_compared_quickly() {
    use std::time::{Duration, Instant};

    for (what, per_day, amounts, files) in [
        ("each its own", 4, 20_000, 1),
        ("habits", 4, 5, 1),
        ("dozens of one", 9, 1, 1),
        ("habits, two files", 4, 5, 2),
        ("dozens of one, two files", 9, 1, 2),
    ] {
        let entries = |name: &str, later: i64| -> Vec<Transaction> {
            let entry = |n: i64| booked(name, -100 - n % amounts, day(1).add_days(later - n / per_day), None);
            (0..20_000).map(entry).collect()
        };
        let (mut db, account) = setup();
        for file in entries("Backerei Schmidt", 0).chunks(20_000 / files) {
            import(&mut db, account, file);
        }
        let mut sync = report(account, entries(BAKERY, 1));
        sync.transactions.as_mut().unwrap().from = day(1).add_days(-20_000);
        let started = Instant::now();
        let summary = db.apply_sync_batch(sync).unwrap();
        let took = started.elapsed();
        eprintln!("{what}: {took:?}, {} left out", summary.matched_elsewhere.count);
        assert!(took < Duration::from_secs(2), "{what}: {took:?}");
    }
}
