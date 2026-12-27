/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests (see `kontofux-fuzz`) of the parsers in this crate that
//! read data from outside, and of applying what the banking backend read
//! (imported statements, bank syncs): the plain-text settings file, attachment blobs and the database
//! envelope (whose header is parsed before anything is authenticated; a
//! mutated key block fails its header check before the key derivation
//! could use mutated parameters). The database plaintext is authenticated
//! too, but its decoder is mutation-tested anyway as a second line: an
//! encoding bug must not turn into a huge allocation.

use std::collections::HashSet;
use std::fs;

use kontofux_fuzz::{leb128, xml, Campaign, TrackingAllocator};

use crate::crypto::{self, BlobKey, DatabaseKey, TEST_KDF};
use crate::schema::{self, tests::sample_database, CURRENT_VERSION};
use crate::settings::{self, MAX_SETTINGS_LEN};
use crate::test_util::TempDir;
use crate::BookingStatus;
use crate::{
    AccountType, BackendId, BankAccount, ConnectionKind, Currency, Database, Date, FinTsPinTan, LinkDecision, Money,
    PendingReport, SyncBatch, SyncSummary, SyncedTransactions, Timestamp, Transaction, TransactionProvenance,
};

/// The day imports in these tests happen.
const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();

/// Imported statements of hostile entries (repeated and reused references,
/// identical bookings, pending entries next to the bookings that supersede
/// them), after a sync of others with pending entries: importing twice adds
/// nothing, and a deleted entry doesn't come back.
#[test]
fn imported_statements_apply_safely() {
    let corpus: [&[u8]; 3] = [&[0; 48], &[7, 1, 3, 4, 5, 6, 9, 8, 2, 10, 11, 12, 13, 14, 15, 16, 17, 18], &[0xff; 96]];
    Campaign::new("import", corpus).iterations(2_000).max_len(768).run(|data| {
        let (synced, imported) = data.split_at(data.len() / 2);
        let mut db = Database::default();
        let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        apply_as_sync(&mut db, id, sync_entries(synced));
        let mut entries = sync_entries(imported);
        let source = crate::TransactionSource::FileImport(crate::ImportFormat::Camt);
        entries.iter_mut().for_each(|tx| tx.provenance.source = source);
        let statement = crate::ParsedStatement { transactions: entries, ..Default::default() };

        let _ = db.match_import_account(&statement);
        let first = db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));
        assert!(first.imported + first.replaced_pending <= statement.transactions.len());
        assert_consistent(&db);

        let before = db.transactions.clone();
        let again = db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));
        assert_eq!((again.imported, again.replaced_pending), (0, 0), "importing twice adds nothing");
        assert_eq!(db.transactions, before);

        if let Some(deleted) = db.transactions.iter().rev().find(|tx| tx.account_id == id).cloned() {
            db.remove_transaction(deleted.id).unwrap();
            db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));
            assert!(!came_back(&db, &deleted), "a deleted entry came back");
        }
    });
}

/// Applies `entries` as a bank sync of May 2026 to `account_id` (linking it
/// first if needed).
fn apply_as_sync(db: &mut Database, account_id: u64, entries: Vec<Transaction>) -> SyncSummary {
    apply_with(db, account_id, entries, PendingReport::WithBooked)
}

/// [`apply_as_sync`], with what the sync knows of the pending entries.
fn apply_with(db: &mut Database, account_id: u64, entries: Vec<Transaction>, pending: PendingReport) -> SyncSummary {
    if db.account_link(account_id).is_none() {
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
        let remote = BankAccount { backend_ref: Some("1".into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account_id))]).unwrap();
    }
    let connection_id = db.account_link(account_id).unwrap().connection_id;
    let (from, to) = (Date::new(2026, 5, 1).unwrap(), Date::new(2026, 5, 31).unwrap());
    db.apply_sync_batch(SyncBatch {
        connection_id,
        account_id,
        fetched_at: Timestamp(1_780_000_000),
        fetched_on: to,
        booked_balance: None,
        available_balance: None,
        balance_details: crate::BankExtras::default(),
        statements: Vec::new(),
        transactions: Some(SyncedTransactions {
            from,
            to,
            entries,
            complete: true,
            pending,
            pending_list_failure: None,
            unreadable: false,
        }),
        holdings: None,
        security_movements: None,
        movements_need_tan: None,
    })
    .unwrap()
}

/// Whether a transaction with the identity of the deleted `deleted` (status,
/// bank reference, fingerprint with occurrence) is stored again.
fn came_back(db: &Database, deleted: &Transaction) -> bool {
    db.transactions.iter().any(|tx| {
        tx.status.is_booked() == deleted.status.is_booked()
            && tx.provenance.bank_ref == deleted.provenance.bank_ref
            && tx.provenance.fingerprint == deleted.provenance.fingerprint
    })
}

/// What every merge must leave: unique ids, attachments and payment orders
/// pointing at transactions that exist, and nothing else the consistency
/// report finds.
fn assert_consistent(db: &Database) {
    let ids: HashSet<u64> = db.transactions.iter().map(|tx| tx.id).collect();
    assert_eq!(ids.len(), db.transactions.len(), "transaction ids are unique");
    assert!(db.attachments.iter().filter_map(|a| a.transaction_id).all(|id| ids.contains(&id)));
    let report = db.consistency_report();
    assert!(report.is_clean(), "{report}");
}

/// Bank syncs of hostile entries — repeated and reused references, pending
/// entries, identical bookings — applied in sequence to the same account,
/// with a deletion in between.
#[test]
fn sync_batches_merge_safely() {
    let corpus: [&[u8]; 3] = [&[0; 32], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16], &[0xff; 64]];
    Campaign::new("sync", corpus).iterations(2_000).max_len(512).run(|data| {
        let (first, second) = data.split_at(data.len() / 2);
        let mut db = Database::default();
        let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        // Whatever the bank says of its own list of pending entries.
        let reports =
            [PendingReport::WithBooked, PendingReport::Listed, PendingReport::Unknown, PendingReport::NeedsTan];
        let [before, report] = [data.first(), data.last()].map(|byte| reports[usize::from(*byte.unwrap_or(&0) % 4)]);
        apply_with(&mut db, id, sync_entries(first), before);
        assert_consistent(&db);
        apply_with(&mut db, id, sync_entries(second), report);
        assert_consistent(&db);

        let again = apply_with(&mut db, id, sync_entries(second), report);
        assert_eq!(again.new_transactions, 0, "a repeated sync adds nothing");
        assert_consistent(&db);

        if let Some(deleted) = db.transactions.first().cloned() {
            db.remove_transaction(deleted.id).unwrap();
            apply_with(&mut db, id, sync_entries(second), report);
            assert!(!came_back(&db, &deleted), "a deleted entry came back");
            assert_consistent(&db);
        }
    });
}

/// Transactions made from `bytes`, six bytes each, drawn from small value
/// sets so that duplicates, shared references and identical bookings are
/// common.
fn sync_entries(bytes: &[u8]) -> Vec<Transaction> {
    const PARTIES: [&str; 4] = ["Shop", "shop ", "Rent", ""];
    bytes
        .chunks_exact(6)
        .map(|b| Transaction {
            counterparty: PARTIES[usize::from(b[0] % 4)].to_owned(),
            purpose: ["", "Card payment 0815 Berlin", "x"][usize::from(b[1] % 3)].to_owned(),
            amount: Money::from_minor(i64::from(b[2] % 5) - 2, Currency::EUR),
            booking_date: Date::new(2026, 5, u32::from(b[3] % 31) + 1).unwrap(),
            status: [BookingStatus::Pending, BookingStatus::Booked, BookingStatus::Future][usize::from(b[4] % 3)],
            end_to_end_reference: (b[4] % 5 == 1).then(|| "E2E-1".to_owned()),
            counterparty_iban: (b[5] % 4 == 0).then(|| "DE02120300000000202051".to_owned()),
            provenance: TransactionProvenance {
                bank_ref: match b[5] % 6 {
                    0 | 1 => None,
                    2 => Some("NONREF".to_owned()),
                    n => Some(format!("R{}", n % 2)),
                },
                ..TransactionProvenance::default()
            },
            ..Transaction::default()
        })
        .collect()
}

const SETTINGS_VALUES: &[&str] = &[
    "",
    "0",
    "-1",
    "4294967296",
    "german",
    "GERMAN",
    "comma",
    "true",
    "1",
    "ÄÖÜ",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
];

#[test]
fn settings_files_load_safely() {
    let dir = TempDir::new("settings-fuzz");
    let path = dir.join("settings.xml");
    let defaults = fs::read({
        settings::save(&path, &crate::Settings::default()).unwrap();
        &path
    })
    .unwrap();
    let full = b"<?xml version=\"1.0\"?><settings><language>german</language>\
        <thousands-separator-enabled>false</thousands-separator-enabled><decimal-separator>period</decimal-separator>\
        <fints-product-id>ABCDEF0123456789ABCDEF012</fints-product-id>\
        <flicker><width>99999</width><frames-per-second>0</frames-per-second></flicker></settings>";
    Campaign::new("settings", [defaults, full.to_vec()])
        .dictionary(["<flicker>", "<width>", "4294967296", "-1", "english", "<language>", "&lt;"])
        .generator(|rng, corpus| {
            let document = rng.pick(corpus);
            xml::mutate_values(rng, document, SETTINGS_VALUES)
        })
        .iterations(1_500)
        .max_allocation(1 << 20)
        .run(|data| {
            fs::write(&path, data).unwrap();
            if let Ok(loaded) = settings::load(&path) {
                assert_eq!(loaded.flicker, loaded.flicker.clamped());
            }
        });
}

/// Regression test: an oversized settings file is refused without being
/// read into memory.
#[test]
fn oversized_settings_files_are_refused() {
    let dir = TempDir::new("settings-large");
    let path = dir.join("settings.xml");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_SETTINGS_LEN as u64 + 1).unwrap();
    TrackingAllocator::reset_peak();
    assert!(matches!(settings::load(&path), Err(settings::SettingsError::TooLarge)));
    assert!(TrackingAllocator::peak() < 1 << 20);
}

#[test]
fn sealed_databases_open_safely() {
    let key = DatabaseKey::create("password", TEST_KDF).unwrap();
    let plaintexts = [b"database".to_vec(), Vec::new(), vec![0xCD; 2000]];
    let sealed = plaintexts.clone().map(|plaintext| crypto::seal(&key, CURRENT_VERSION, &plaintext).unwrap());
    Campaign::new("sealed databases", sealed).iterations(2_000).max_allocation(1 << 20).run(|data| {
        // Authenticated: only an unchanged file opens, to its plaintext.
        if let Ok(opened) = crypto::open("password", data, CURRENT_VERSION, TEST_KDF) {
            assert!(plaintexts.iter().any(|plaintext| plaintext == opened.plaintext.as_slice()));
        }
    });
}

#[test]
fn attachment_blobs_open_safely() {
    let key = BlobKey::from_bytes(&[0x42; 32]);
    let id = [7u8; 16];
    let sealed = [b"%PDF-1.7 statement".to_vec(), Vec::new(), vec![0xAB; 3000]]
        .map(|plaintext| crypto::seal_blob(&key, &id, &plaintext).unwrap());
    Campaign::new("attachment blobs", sealed).iterations(3_000).max_allocation(1 << 20).run(|data| {
        // Authenticated: only an unchanged blob opens, to its plaintext.
        if let Ok(plaintext) = crypto::open_blob(&key, &id, data) {
            assert!([b"%PDF-1.7 statement".as_slice(), b"", &[0xAB; 3000]].contains(&plaintext.as_slice()));
        }
    });
}

#[test]
fn database_plaintext_decodes_safely() {
    let sample = schema::encode(&sample_database()).unwrap().to_vec();
    let empty = schema::encode(&Database::default()).unwrap().to_vec();
    Campaign::new("database plaintext", [sample, empty]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        // Whatever decodes is checked without panicking.
        if let Ok(database) = schema::decode(CURRENT_VERSION, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn version_1_database_plaintext_decodes_and_migrates_safely() {
    let sample = crate::schema::tests::v1_fixture_plaintext().to_vec();
    Campaign::new("version 1 database plaintext", [sample]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        if let Ok(database) = schema::decode(1, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn version_2_database_plaintext_decodes_and_migrates_safely() {
    let sample = crate::schema::tests::v2_fixture_plaintext().to_vec();
    Campaign::new("version 2 database plaintext", [sample]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        if let Ok(database) = schema::decode(2, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn version_3_database_plaintext_decodes_and_migrates_safely() {
    let sample = crate::schema::tests::v3_fixture_plaintext().to_vec();
    Campaign::new("version 3 database plaintext", [sample]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        if let Ok(database) = schema::decode(3, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn version_4_database_plaintext_decodes_and_migrates_safely() {
    let sample = crate::schema::tests::v4_fixture_plaintext().to_vec();
    Campaign::new("version 4 database plaintext", [sample]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        if let Ok(database) = schema::decode(4, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn version_5_database_plaintext_decodes_and_migrates_safely() {
    let sample = crate::schema::tests::v5_fixture_plaintext().to_vec();
    Campaign::new("version 5 database plaintext", [sample]).iterations(3_000).max_allocation(4 << 20).run(|data| {
        if let Ok(database) = schema::decode(5, data) {
            let _ = database.consistency_report();
        }
    });
}

#[test]
fn huge_declared_lengths_in_the_database_plaintext_are_refused_cheaply() {
    // A varint claiming u64::MAX / 4 GiB / 64 MiB in place of every byte
    // of the sample: wherever a length or count is read, the claim exceeds
    // the input and must fail without allocating anything near it.
    let sample = schema::encode(&sample_database()).unwrap();
    for claim in [u64::MAX, u64::from(u32::MAX), 64 << 20] {
        let varint = leb128(claim);
        for at in 0..sample.len() {
            let mut data = sample[..at].to_vec();
            data.extend_from_slice(&varint);
            data.extend_from_slice(&sample[at + 1..]);
            for version in 1..=CURRENT_VERSION {
                TrackingAllocator::reset_peak();
                let _ = schema::decode(version, &data);
                let peak = TrackingAllocator::peak();
                assert!(peak < 4 << 20, "version {version}, claim {claim} at {at}: {peak} bytes");
            }
        }
    }
}

/// Found by `imported_statements_apply_safely`: four identical pending
/// entries from a sync; a statement lists three of them still pending and
/// a booking that succeeds the fourth. Importing it again found the
/// pending entry the booking had taken over among the three, and added it.
#[test]
fn a_booking_succeeds_the_pending_entry_its_statement_no_longer_lists() {
    let shop = |status: BookingStatus, day: u32, bank_ref: Option<&str>| Transaction {
        counterparty: "Shop".into(),
        amount: Money::from_minor(-2, Currency::EUR),
        booking_date: Date::new(2026, 5, day).unwrap(),
        status,
        provenance: TransactionProvenance { bank_ref: bank_ref.map(Into::into), ..TransactionProvenance::default() },
        ..Transaction::default()
    };
    let mut db = Database::default();
    let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    apply_as_sync(&mut db, id, vec![shop(BookingStatus::Pending, 1, None); 4]);
    let source = crate::TransactionSource::FileImport(crate::ImportFormat::Camt);
    let mut entries = vec![
        shop(BookingStatus::Pending, 1, None),
        shop(BookingStatus::Booked, 5, Some("R0")),
        shop(BookingStatus::Pending, 1, None),
        shop(BookingStatus::Pending, 1, None),
    ];
    entries.iter_mut().for_each(|tx| tx.provenance.source = source);
    let statement = crate::ParsedStatement { transactions: entries, ..Default::default() };

    let first = db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));
    let before = db.transactions.clone();
    let again = db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));

    assert_eq!((first.imported, first.replaced_pending, first.skipped_duplicates), (0, 1, 3));
    assert_eq!((again.imported, again.replaced_pending, again.skipped_duplicates), (0, 0, 4));
    assert_eq!(db.transactions, before);
    assert_eq!(
        db.transactions.iter().filter(|tx| !tx.status.is_booked()).count(),
        3,
        "the three still listed stay pending"
    );
}
