/* import/file_tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Imports of files as the user makes them: possible duplicates, the
//! user's decisions about them, and the record of each import.

use super::*;
use crate::extras::keys;
use crate::{
    AccountType, BackendId, BankAccount, BookingStatus, ConnectionKind, Currency, Date, FinTsPinTan, ImportFormat,
    ImportedIn, LinkDecision, Money, SyncBatch, SyncedTransactions, Timestamp, Transaction, TransactionProvenance,
    TransactionSource,
};

/// The day imports in these tests happen.
const TODAY: Date = Date::new(2026, 11, 16).unwrap();
const NOW: Timestamp = Timestamp(1_790_000_000);

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

/// A database with one account, linked to a bank connection (1).
fn setup() -> (Database, u64) {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
    let account = db.add_account("Bank", "Card".into(), AccountType::CreditCard, eur(0));
    let remote = BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
    (db, account)
}

fn booking(party: &str, purpose: &str, minor: i64, date: Date) -> Transaction {
    Transaction {
        counterparty: party.into(),
        purpose: purpose.into(),
        amount: eur(minor),
        booking_date: date,
        ..Transaction::default()
    }
}

/// Stores `entries` as a bank sync of account `account` would.
fn sync(db: &mut Database, account: u64, entries: Vec<Transaction>) {
    let connection = db.bank_connections[0].id;
    db.apply_sync_batch(SyncBatch {
        connection_id: connection,
        account_id: account,
        fetched_at: Timestamp(1_000),
        fetched_on: day(28),
        booked_balance: None,
        available_balance: None,
        balance_details: crate::BankExtras::default(),
        statements: Vec::new(),
        transactions: Some(SyncedTransactions {
            from: day(1),
            to: day(28),
            entries,
            complete: true,
            pending: crate::PendingReport::WithBooked,
            pending_list_failure: None,
            unreadable: false,
        }),
        holdings: None,
        security_movements: None,
        movements_need_tan: None,
    })
    .unwrap();
}

/// A table file's entry, as `kontofux-banking-app` makes it.
fn csv_entry(party: &str, minor: i64, date: Date) -> Transaction {
    Transaction {
        provenance: TransactionProvenance {
            source: TransactionSource::FileImport(ImportFormat::Csv),
            ..TransactionProvenance::default()
        },
        ..booking(party, "", minor, date)
    }
}

fn statement(entries: Vec<Transaction>) -> ParsedStatement {
    ParsedStatement { transactions: entries, ..ParsedStatement::default() }
}

fn record() -> ImportRecord {
    ImportRecord { file_name: "Umsaetze.csv".into(), format: ImportFormat::Csv, profile: None }
}

fn import(db: &mut Database, account: u64, file: &ParsedStatement, decisions: &DuplicateDecisions) -> ImportOutcome {
    let part = ImportPart { position: 0, statement: file, account_id: account };
    db.import_file(&record(), &[part], decisions, TODAY, NOW)
}

fn with_party<'a>(db: &'a Database, party: &str) -> Vec<&'a Transaction> {
    db.transactions.iter().filter(|tx| tx.counterparty == party).collect()
}

/// The synced card payment and the same payment in the card's CSV export,
/// two days apart and with other texts: nothing but amount and date tie
/// them.
fn synced_and_exported() -> (Database, u64, ParsedStatement) {
    let (mut db, account) = setup();
    sync(&mut db, account, vec![booking("REWE Markt GmbH", "Kartenzahlung", -2_350, day(10))]);
    let file = statement(vec![csv_entry("REWE SAGT DANKE", -2_350, day(12)), csv_entry("Bakery", -350, day(12))]);
    (db, account, file)
}

#[test]
fn a_possible_duplicate_nobody_decided_about_is_imported_and_noted() {
    let (mut db, account, file) = synced_and_exported();
    let synced = with_party(&db, "REWE Markt GmbH")[0].clone();

    let outcome = import(&mut db, account, &file, &DuplicateDecisions::default());

    let [found] = outcome.possible_duplicates[..] else { panic!("{:?}", outcome.possible_duplicates) };
    assert_eq!(
        found,
        PossibleDuplicate { statement: 0, entry: 0, existing: synced.id, confidence: DuplicateConfidence::Strong }
    );
    let imported = with_party(&db, "REWE SAGT DANKE");
    assert_eq!(imported.len(), 1, "never left out unasked");
    assert!(imported[0].extras.has(keys::POSSIBLE_DUPLICATE));
    assert!(!with_party(&db, "Bakery")[0].extras.has(keys::POSSIBLE_DUPLICATE));
    assert_eq!(*with_party(&db, "REWE Markt GmbH")[0], synced, "the bank's booking stays as it was");
    let summary = outcome.summaries[0];
    assert_eq!((summary.imported, summary.possible_duplicates, summary.left_out), (2, 1, 0));
    assert_eq!(summary.certainly_new(), 1);
}

#[test]
fn a_possible_duplicate_the_user_skips_is_left_out_and_the_bank_s_booking_stays() {
    let (mut db, account, file) = synced_and_exported();
    let synced = with_party(&db, "REWE Markt GmbH")[0].clone();
    let preview = db.account_snapshot(account).unwrap().import_parts(
        &[ImportPart { position: 0, statement: &file, account_id: account }],
        &DuplicateDecisions::default(),
        TODAY,
        NOW,
    );
    let decisions = DuplicateDecisions::preselected(&preview.possible_duplicates);

    let outcome = import(&mut db, account, &file, &decisions);

    assert!(with_party(&db, "REWE SAGT DANKE").is_empty());
    assert_eq!(*with_party(&db, "REWE Markt GmbH")[0], synced);
    assert_eq!(with_party(&db, "Bakery").len(), 1);
    let summary = outcome.summaries[0];
    assert_eq!((summary.imported, summary.possible_duplicates, summary.left_out), (1, 1, 1));
    assert_eq!(summary.certainly_new(), 1, "the bakery");
    let batch = db.import_batch(outcome.batch.unwrap()).unwrap();
    assert_eq!(batch.counts, ImportCounts { added: 1, known: 0, skipped: 1, unreadable: 0 });
}

#[test]
fn a_possible_duplicate_the_user_imports_is_not_noted() {
    let (mut db, account, file) = synced_and_exported();
    let preview = db.account_snapshot(account).unwrap().import_parts(
        &[ImportPart { position: 0, statement: &file, account_id: account }],
        &DuplicateDecisions::default(),
        TODAY,
        NOW,
    );
    let mut decisions = DuplicateDecisions::default();
    decisions.decide(&preview.possible_duplicates[0], DuplicateDecision::Import);

    import(&mut db, account, &file, &decisions);

    let imported = with_party(&db, "REWE SAGT DANKE");
    assert_eq!(imported.len(), 1);
    assert!(!imported[0].extras.has(keys::POSSIBLE_DUPLICATE));
}

#[test]
fn the_preview_on_a_copy_predicts_the_import() {
    let (mut db, account, file) = synced_and_exported();
    let parts = [ImportPart { position: 3, statement: &file, account_id: account }];
    let mut snapshot = db.account_snapshot(account).unwrap();
    let preview = snapshot.import_parts(&parts, &DuplicateDecisions::default(), TODAY, NOW);
    let decisions = DuplicateDecisions::preselected(&preview.possible_duplicates);
    let preview = db.account_snapshot(account).unwrap().import_parts(&parts, &decisions, TODAY, NOW);

    let outcome = db.import_file(&record(), &parts, &decisions, TODAY, NOW);

    assert_eq!(outcome.summaries, preview.summaries);
    assert_eq!(outcome.possible_duplicates, preview.possible_duplicates);
    assert_eq!(outcome.possible_duplicates[0].statement, 3, "named by the caller's position");
    assert_eq!(preview.batch, None, "a preview records nothing");
}

#[test]
fn a_decision_counts_only_for_the_pair_it_was_made_for() {
    let (mut db, account, file) = synced_and_exported();
    let preview = db.account_snapshot(account).unwrap().import_parts(
        &[ImportPart { position: 0, statement: &file, account_id: account }],
        &DuplicateDecisions::default(),
        TODAY,
        NOW,
    );
    let decisions = DuplicateDecisions::preselected(&preview.possible_duplicates);
    // Meanwhile the user deleted the bank's booking, and another sync
    // brought a booking of the same amount on another day.
    let synced = with_party(&db, "REWE Markt GmbH")[0].id;
    db.remove_transaction(synced).unwrap();
    sync(&mut db, account, vec![booking("REWE Markt GmbH", "Kartenzahlung 2", -2_350, day(13))]);

    let outcome = import(&mut db, account, &file, &decisions);

    assert_eq!(with_party(&db, "REWE SAGT DANKE").len(), 1, "skipped only for the pair the user saw");
    assert_eq!(outcome.summaries[0].left_out, 0);
    assert_ne!(outcome.possible_duplicates[0].existing, synced);
}

#[test]
fn bookings_of_the_file_s_own_source_and_pending_ones_are_no_possible_duplicates() {
    let (mut db, account) = setup();
    // An earlier export of the same card, read another way (other texts).
    import(&mut db, account, &statement(vec![csv_entry("Cafe Central", -420, day(9))]), &DuplicateDecisions::default());
    let pending = Transaction { status: BookingStatus::Pending, ..booking("Cinema", "", -1_200, day(10)) };
    sync(&mut db, account, vec![pending]);

    let file = statement(vec![csv_entry("CAFE CENTRAL WIEN", -420, day(10)), csv_entry("KINO", -1_200, day(10))]);
    let outcome = import(&mut db, account, &file, &DuplicateDecisions::default());

    assert!(outcome.possible_duplicates.is_empty(), "{:?}", outcome.possible_duplicates);
}

#[test]
fn an_entry_made_by_hand_can_be_a_possible_duplicate() {
    let (mut db, account) = setup();
    db.add_transaction(account, booking("Hardware store", "", -8_999, day(10))).unwrap();

    let outcome = import(
        &mut db,
        account,
        &statement(vec![csv_entry("BAUHAUS", -8_999, day(11))]),
        &DuplicateDecisions::default(),
    );

    assert_eq!(outcome.possible_duplicates.len(), 1);
}

#[test]
fn a_file_entry_could_be_a_pending_one_of_the_bank() {
    let (mut db, account) = setup();
    sync(&mut db, account, vec![booking("Hotel", "Booking 4711", -45_000, day(10))]);
    let pending = Transaction { status: BookingStatus::Pending, ..csv_entry("HOTEL ADLER", -45_000, day(9)) };

    let outcome = import(&mut db, account, &statement(vec![pending]), &DuplicateDecisions::default());

    assert_eq!(outcome.possible_duplicates.len(), 1);
}

#[test]
fn a_booking_recognised_across_sources_is_no_possible_duplicate_of_another_entry() {
    let (mut db, account) = setup();
    let purpose = "Rechnung 2026-0815 Stadtwerke";
    sync(&mut db, account, vec![booking("Stadtwerke", purpose, -6_000, day(10))]);
    // The same booking (its purpose identifies it), and a second payment
    // of the amount two days later.
    let same = Transaction { purpose: purpose.into(), ..csv_entry("STADTWERKE", -6_000, day(10)) };
    let file = statement(vec![same, csv_entry("Stadtwerke", -6_000, day(12))]);

    let outcome = import(&mut db, account, &file, &DuplicateDecisions::default());

    assert_eq!(outcome.summaries[0].skipped_duplicates, 1, "recognised as before");
    assert!(outcome.possible_duplicates.is_empty(), "its booking is taken: {:?}", outcome.possible_duplicates);
}

#[test]
fn an_entry_recognised_as_a_booking_is_no_possible_duplicate_of_another() {
    let (mut db, account) = setup();
    let purpose = "Rechnung 2026-0815 Stadtwerke";
    let other = booking("Stadtwerke", "Abschlag", -6_000, day(12));
    sync(&mut db, account, vec![booking("Stadtwerke", purpose, -6_000, day(10)), other]);
    let same = Transaction { purpose: purpose.into(), ..csv_entry("STADTWERKE", -6_000, day(10)) };
    let file = statement(vec![same, csv_entry("Kiosk", -250, day(11))]);

    let outcome = import(&mut db, account, &file, &DuplicateDecisions::default());

    assert_eq!((outcome.summaries[0].skipped_duplicates, outcome.summaries[0].imported), (1, 1));
    assert!(outcome.possible_duplicates.is_empty(), "{:?}", outcome.possible_duplicates);
}

#[test]
fn a_stored_booking_is_paired_with_one_entry_of_a_file_only() {
    let (mut db, account) = setup();
    sync(&mut db, account, vec![booking("Cafe", "Kartenzahlung", -420, day(10))]);
    // A file with a statement per day.
    let first = statement(vec![csv_entry("CAFE AM MARKT", -420, day(10))]);
    let second = statement(vec![csv_entry("CAFE AM MARKT", -420, day(11))]);
    let parts = [
        ImportPart { position: 0, statement: &first, account_id: account },
        ImportPart { position: 1, statement: &second, account_id: account },
    ];
    let preview =
        db.account_snapshot(account).unwrap().import_parts(&parts, &DuplicateDecisions::default(), TODAY, NOW);
    assert_eq!(preview.possible_duplicates.len(), 1, "{:?}", preview.possible_duplicates);
    let confidence = preview.possible_duplicates[0].confidence;
    assert_eq!(confidence, DuplicateConfidence::Weak, "the other statement has a candidate too");
    let mut skip_all = DuplicateDecisions::default();
    for statement in 0..2 {
        let candidate = PossibleDuplicate { statement, ..preview.possible_duplicates[0] };
        skip_all.decide(&candidate, DuplicateDecision::Skip);
    }

    let outcome = db.import_file(&record(), &parts, &skip_all, TODAY, NOW);

    let left_out: usize = outcome.summaries.iter().map(|summary| summary.left_out).sum();
    assert_eq!(left_out, 1, "one booking stands for one entry");
    assert_eq!(with_party(&db, "CAFE AM MARKT").len(), 1);
}

#[test]
fn an_import_is_recorded_and_its_new_transactions_name_it() {
    let (mut db, account, file) = synced_and_exported();
    let before: Vec<u64> = db.transactions.iter().map(|tx| tx.id).collect();

    let outcome = import(&mut db, account, &file, &DuplicateDecisions::default());

    let batch = outcome.batch.unwrap();
    let recorded = db.import_batch(batch).unwrap();
    assert_eq!(
        (recorded.file_name.as_str(), recorded.format, recorded.imported_at),
        ("Umsaetze.csv", ImportFormat::Csv, NOW)
    );
    assert_eq!(recorded.accounts, [account]);
    assert_eq!(recorded.counts, ImportCounts { added: 2, known: 0, skipped: 0, unreadable: 0 });
    for tx in db.transactions.iter() {
        let expected = (!before.contains(&tx.id)).then(|| ImportedIn::new(batch));
        assert_eq!(tx.provenance.import_batch, expected, "{}", tx.counterparty);
    }

    // The same file again: nothing new, recorded all the same.
    let again = import(&mut db, account, &file, &DuplicateDecisions::default());
    let recorded = db.import_batch(again.batch.unwrap()).unwrap();
    assert_eq!(recorded.counts, ImportCounts { added: 0, known: 2, skipped: 0, unreadable: 0 });
    assert!(db.transactions.iter().all(|tx| tx.provenance.import_batch.as_ref().is_none_or(|i| i.batch == batch)));
}

#[test]
fn what_a_file_says_about_membership_is_never_believed() {
    let (mut db, account) = setup();
    let forged = Transaction {
        provenance: TransactionProvenance {
            import_batch: Some(ImportedIn { batch: 77, edited: true, reported_by_bank: true, also_in: Box::default() }),
            ..csv_entry("Shop", -100, day(3)).provenance
        },
        ..csv_entry("Shop", -100, day(3))
    };

    db.import_transactions(&statement(vec![forged.clone()]), account, TODAY, NOW);
    let outcome = import(
        &mut db,
        account,
        &statement(vec![Transaction { amount: eur(-200), ..forged }]),
        &DuplicateDecisions::default(),
    );

    let batches: Vec<Option<ImportedIn>> =
        db.transactions.iter().map(|tx| tx.provenance.import_batch.clone()).collect();
    assert_eq!(batches, [None, Some(ImportedIn::new(outcome.batch.unwrap()))]);
}

#[test]
fn a_part_for_an_account_that_is_gone_imports_nothing_and_isn_t_recorded() {
    let (mut db, _) = setup();
    let file = statement(vec![csv_entry("Shop", -100, day(3))]);
    let outcome = db.import_file(
        &record(),
        &[ImportPart { position: 0, statement: &file, account_id: 99 }],
        &DuplicateDecisions::default(),
        TODAY,
        NOW,
    );
    assert_eq!((outcome.batch, outcome.summaries), (None, vec![ImportSummary::default()]));
    assert!(db.transactions.is_empty() && db.import_batches().is_empty());
}

#[test]
fn a_bank_sync_that_reports_an_imported_booking_makes_it_the_bank_s() {
    let (mut db, account) = setup();
    let purpose = "Beitrag Verein 2026 Mitglied 4711";
    let file = statement(vec![
        Transaction { purpose: purpose.into(), ..csv_entry("Verein", -3_000, day(5)) },
        csv_entry("Kiosk", -250, day(5)),
    ]);
    let batch = import(&mut db, account, &file, &DuplicateDecisions::default()).batch.unwrap();
    // Another file of the same bookings doesn't.
    let camt = Transaction {
        provenance: TransactionProvenance {
            source: TransactionSource::FileImport(ImportFormat::Camt),
            ..TransactionProvenance::default()
        },
        ..booking("VEREIN E.V.", purpose, -3_000, day(5))
    };
    db.import_transactions(&statement(vec![camt]), account, TODAY, NOW);
    assert!(db.transactions.iter().all(|tx| tx.provenance.import_batch.as_ref().is_some_and(|i| !i.reported_by_bank)));

    sync(&mut db, account, vec![booking("VEREIN E.V.", purpose, -3_000, day(5))]);

    let reported: Vec<(&str, bool)> = db
        .transactions
        .iter()
        .map(|tx| (tx.counterparty.as_str(), tx.provenance.import_batch.as_ref().unwrap().reported_by_bank))
        .collect();
    assert_eq!(reported, [("Verein", true), ("Kiosk", false)]);
    assert!(db.transactions.iter().all(|tx| tx.provenance.import_batch.as_ref().unwrap().batch == batch));
}

#[test]
fn an_edit_makes_an_imported_transaction_the_user_s() {
    let (mut db, account) = setup();
    let file = statement(vec![csv_entry("Shop", -100, day(3)), csv_entry("Kiosk", -250, day(5))]);
    let batch = import(&mut db, account, &file, &DuplicateDecisions::default()).batch.unwrap();
    let [shop, kiosk] = [0, 1].map(|i| Transaction::clone(&db.transactions[i]));

    // Saved without a change: still as imported.
    db.update_transaction(shop.id, account, shop.clone()).unwrap();
    // A changed value date (which the fingerprint doesn't keep), by a
    // caller that lost the membership on the way.
    let mut changed = kiosk.clone();
    changed.value_date = Some(day(4));
    changed.provenance.import_batch = None;
    db.update_transaction(kiosk.id, account, changed).unwrap();

    let memberships: Vec<ImportedIn> =
        db.transactions.iter().map(|tx| tx.provenance.import_batch.clone().unwrap()).collect();
    assert_eq!(memberships, [ImportedIn::new(batch), ImportedIn { edited: true, ..ImportedIn::new(batch) }]);
}

#[test]
fn a_sync_never_brings_membership_in_an_import() {
    let (mut db, account) = setup();
    let mut entry = booking("Shop", "", -100, day(3));
    entry.provenance.import_batch = Some(ImportedIn::new(1));
    sync(&mut db, account, vec![entry]);
    assert_eq!(db.transactions[0].provenance.import_batch, None);
}

/// A synced booking that a statement of a file is (by its purpose), and,
/// in another statement, a payment of the same amount a day later that
/// only amount and date tie to it.
fn recognised_and_similar(recognised_first: bool) -> (Database, u64, Vec<ParsedStatement>) {
    let (mut db, account) = setup();
    let purpose = "Rechnung 2026-0815 Stadtwerke";
    sync(&mut db, account, vec![booking("Stadtwerke", purpose, -6_000, day(10))]);
    let same = statement(vec![Transaction { purpose: purpose.into(), ..csv_entry("STADTWERKE", -6_000, day(10)) }]);
    let another = statement(vec![csv_entry("STADTWERKE", -6_000, day(11))]);
    let statements = if recognised_first { vec![same, another] } else { vec![another, same] };
    (db, account, statements)
}

#[test]
fn no_statement_pairs_a_booking_another_statement_of_the_file_is() {
    for recognised_first in [true, false] {
        let (mut db, account, statements) = recognised_and_similar(recognised_first);
        let parts: Vec<ImportPart> = statements
            .iter()
            .enumerate()
            .map(|(position, statement)| ImportPart { position, statement, account_id: account })
            .collect();
        let preview =
            db.account_snapshot(account).unwrap().import_parts(&parts, &DuplicateDecisions::default(), TODAY, NOW);
        assert!(preview.possible_duplicates.is_empty(), "{recognised_first}: {:?}", preview.possible_duplicates);

        let outcome = db.import_file(&record(), &parts, &DuplicateDecisions::default(), TODAY, NOW);

        let imported: usize = outcome.summaries.iter().map(|summary| summary.imported).sum();
        assert_eq!(imported, 1, "{recognised_first}: the second payment is a booking of its own");
        assert!(db.transactions.iter().all(|tx| !tx.extras.has(keys::POSSIBLE_DUPLICATE)));
    }
}

fn camt(entry: Transaction) -> Transaction {
    Transaction {
        provenance: TransactionProvenance {
            source: TransactionSource::FileImport(ImportFormat::Camt),
            ..TransactionProvenance::default()
        },
        ..entry
    }
}

#[test]
fn a_later_import_that_holds_a_booking_too_is_noted_on_it() {
    let (mut db, account) = setup();
    let purpose = "Beitrag Verein 2026 Mitglied 4711";
    let file = statement(vec![
        Transaction { purpose: purpose.into(), ..csv_entry("Verein", -3_000, day(5)) },
        csv_entry("Kiosk", -250, day(5)),
    ]);
    let first = import(&mut db, account, &file, &DuplicateDecisions::default()).batch.unwrap();
    // The camt file of the account: the club's fee by its purpose, the
    // kiosk as a possible duplicate the user skips.
    let other = statement(vec![
        camt(booking("VEREIN E.V.", purpose, -3_000, day(5))),
        camt(booking("KIOSK AM PLATZ", "Kartenzahlung", -250, day(6))),
    ]);
    let preview = db.account_snapshot(account).unwrap().import_parts(
        &[ImportPart { position: 0, statement: &other, account_id: account }],
        &DuplicateDecisions::default(),
        TODAY,
        NOW,
    );
    let decisions = DuplicateDecisions::preselected(&preview.possible_duplicates);
    let record = ImportRecord { file_name: "camt.xml".into(), format: ImportFormat::Camt, profile: None };
    let part = ImportPart { position: 0, statement: &other, account_id: account };
    let second = db.import_file(&record, &[part], &decisions, TODAY, NOW).batch.unwrap();

    let named: Vec<Option<ImportedIn>> = db.transactions.iter().map(|tx| tx.provenance.import_batch.clone()).collect();
    let also = |batch| Some(ImportedIn::handed_over(batch, vec![std::num::NonZeroU64::new(second).unwrap()]));
    assert_eq!(named, [also(first), also(first)]);

    // A third import of the first file is noted after the second.
    let third = import(&mut db, account, &file, &DuplicateDecisions::default()).batch.unwrap();
    let both = [second, third].map(|batch| std::num::NonZeroU64::new(batch).unwrap()).to_vec();
    let expected = Some(ImportedIn::handed_over(first, both));
    assert!(db.transactions.iter().all(|tx| tx.provenance.import_batch == expected));
}

#[test]
fn an_earlier_statement_s_entry_makes_a_later_pair_unsure_though_paired_elsewhere() {
    let (mut db, account) = setup();
    sync(
        &mut db,
        account,
        vec![
            booking("Cafe", "Kartenzahlung", -420, day(10)),
            booking("Bakery Schmidt", "Kartenzahlung", -420, day(10)),
        ],
    );
    // The first statement's entry goes with the bakery, but could be the
    // cafe's booking as well.
    let first = statement(vec![csv_entry("BAKERY SCHMIDT", -420, day(10))]);
    let second = statement(vec![csv_entry("CAFE AM MARKT", -420, day(11))]);
    let parts = [
        ImportPart { position: 0, statement: &first, account_id: account },
        ImportPart { position: 1, statement: &second, account_id: account },
    ];

    let preview =
        db.account_snapshot(account).unwrap().import_parts(&parts, &DuplicateDecisions::default(), TODAY, NOW);

    let confidences: Vec<(usize, DuplicateConfidence)> =
        preview.possible_duplicates.iter().map(|found| (found.statement, found.confidence)).collect();
    assert_eq!(confidences, [(0, DuplicateConfidence::Weak), (1, DuplicateConfidence::Weak)]);
}
