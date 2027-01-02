/* tests/earlier_reading.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Databases of Kontofux 0.0.1 and 0.0.2 whose bookings the bank or a file
//! reports again: the library read some texts differently then, and none of
//! these bookings has a reference, so only their texts recognise them
//! (`sync/earlier.rs` of `kontofux-core`).
//!
//! The documents are `fixtures/earlier-reading.sta` and `.camt.xml`. What
//! was stored of them is written down here as those versions read it (the
//! library's commit 86dd6a4, which both releases were built with): generated
//! by that version's reader, not derived from today's.

use kontofux_banking::types::ImportFileRequest;
use kontofux_banking_app::import::to_parsed_statements;
use kontofux_banking_fints::import::read_file;
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, BackendId, BankAccount, ConnectionKind, Currency, Database, Date, FinTsPinTan, ImportFormat,
    LinkDecision, Money, ParsedStatement, SyncBatch, SyncSummary, SyncedTransactions, Timestamp, Transaction,
    TransactionProvenance, TransactionSource,
};

const MT940: &[u8] = include_bytes!("fixtures/earlier-reading.sta");
const CAMT: &[u8] = include_bytes!("fixtures/earlier-reading.camt.xml");
const OWN_IBAN: &str = "DE89370400440532013000";
const OTHER_IBAN: &str = "DE17123456780000000001";
const HOLDER: &str = "Erika Mustermann";
const TODAY: Date = Date::new(2026, 1, 20).unwrap();

fn booking(day: u32, cents: i64, counterparty: &str, purpose: &str) -> Transaction {
    Transaction {
        booking_date: Date::new(2026, 1, day).unwrap(),
        value_date: Date::new(2026, 1, day),
        amount: Money::from_minor(cents, Currency::EUR),
        counterparty: counterparty.into(),
        purpose: purpose.into(),
        ..Transaction::default()
    }
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

/// What 0.0.2 read of [`MT940`].
fn old_mt940() -> Vec<Transaction> {
    let entry = |cents, name: &str, purpose: &str| booking(2, cents, name, purpose);
    vec![
        Transaction { purpose_code: some("SALAWages January"), ..entry(200_000, "Muster Employer", "") },
        Transaction { purpose_code: some("RENT Garage 4"), ..entry(15_000, "Anna Beispiel", "") },
        entry(-65_000, "Landlord", "Rent January"),
        entry(-3_000, "Anna Beispiel", ""),
        entry(-3_000, "Anna Beispiel", ""),
        entry(-2_000, "Sports Club", ""),
        entry(-2_000, "Sports Club", ""),
        entry(-4_500, "Garage", "Old account"),
        entry(-7_000, "Craftsman", "Mistyped"),
        Transaction {
            provenance: TransactionProvenance { bank_ref: some("REF-80"), ..TransactionProvenance::default() },
            ..entry(-8_000, "Utility", "")
        },
        Transaction {
            counterparty_iban: some("DE12500105170648489890"),
            counterparty_bic: some("BYLADEM1001"),
            end_to_end_reference: some("E2E-9"),
            ..entry(-999, "Streaming", "Invoice 9")
        },
        Transaction { counterparty_iban: some("DE02120300000000202051"), ..entry(260_000, "Muster Employer", "") },
        entry(-2_500, "Chess Club", ""),
        Transaction { counterparty_bic: some("BYLADEM1001"), ..entry(-2_500, "Chess Club", "Dues") },
    ]
}

/// What 0.0.2 read of [`CAMT`].
fn old_camt() -> Vec<Transaction> {
    let entry = |cents, name: &str, iban: Option<&str>, purpose: &str| Transaction {
        counterparty_iban: iban.map(str::to_owned),
        ..booking(5, cents, name, purpose)
    };
    vec![
        entry(310, HOLDER, Some(OWN_IBAN), "Interest"),
        entry(310, HOLDER, Some(OWN_IBAN), "Interest"),
        entry(50_000, HOLDER, Some(OWN_IBAN), "Rebooking"),
        entry(-6_100, "", None, "Case 61"),
        entry(-750, "", Some(OTHER_IBAN), "Loan fee"),
        entry(8_800, HOLDER, None, "Refund 88"),
        entry(2_500, "Anna Beispiel", Some(OTHER_IBAN), "Ordinary"),
    ]
}

/// What this version reads of `document`.
fn read(document: &[u8]) -> ParsedStatement {
    let file = read_file(&ImportFileRequest::statement(None, document.to_vec())).unwrap();
    to_parsed_statements(file).remove(0)
}

/// How bookings come into an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Sync,
    File,
}

const WAYS: [(Way, Way); 4] =
    [(Way::Sync, Way::Sync), (Way::File, Way::File), (Way::Sync, Way::File), (Way::File, Way::Sync)];

/// A database with one account (its id is 1), linked to a bank.
fn database() -> Database {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "37040044".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
    let zero = Money::from_minor(0, Currency::EUR);
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
    let remote = BankAccount { iban: some(OWN_IBAN), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(account))]).unwrap();
    let stored = db.account_mut(account).unwrap();
    (stored.iban, stored.owner) = (some(OWN_IBAN), some(HOLDER));
    db
}

/// How many of `entries` were new, and known, after they came `way`.
fn bring(db: &mut Database, way: Way, format: ImportFormat, entries: Vec<Transaction>) -> (usize, usize, usize) {
    match way {
        Way::File => {
            let source = TransactionSource::FileImport(format);
            let transactions = entries
                .into_iter()
                .map(|tx| Transaction { provenance: TransactionProvenance { source, ..tx.provenance }, ..tx })
                .collect();
            let statement = ParsedStatement { transactions, ..ParsedStatement::default() };
            let summary = db.import_transactions(&statement, 1, TODAY, Timestamp(0));
            (summary.imported, summary.skipped_duplicates, summary.completed)
        }
        Way::Sync => {
            let SyncSummary { new_transactions, duplicates, completed, .. } = db
                .apply_sync_batch(SyncBatch {
                    connection_id: 1,
                    account_id: 1,
                    fetched_at: Timestamp(1),
                    fetched_on: TODAY,
                    booked_balance: None,
                    available_balance: None,
                    balance_details: kontofux_core::BankExtras::default(),
                    statements: Vec::new(),
                    transactions: Some(SyncedTransactions {
                        from: Date::new(2026, 1, 1).unwrap(),
                        to: TODAY,
                        entries,
                        complete: true,
                        pending: kontofux_core::PendingReport::WithBooked,
                        pending_list_failure: None,
                        unreadable: false,
                    }),
                    holdings: None,
                    security_movements: None,
                    movements_need_tan: None,
                })
                .unwrap();
            (new_transactions, duplicates, completed)
        }
    }
}

/// Notes what migrating a database of 0.0.2 notes (tested with a real one
/// in `kontofux-core`): all that is stored was read by it.
fn written_by_0_0_2(mut db: Database) -> Database {
    let highest = db.transactions.iter().map(|tx| tx.id).max().unwrap();
    let mut extras = db.account(1).unwrap().extras.edit();
    extras.put(keys::READ_EARLIER_THROUGH, i64::try_from(highest).unwrap());
    db.account_mut(1).unwrap().extras = extras.build();
    db
}

fn stored(way: Way, format: ImportFormat, old: Vec<Transaction>) -> Database {
    let mut db = database();
    let count = old.len();
    assert_eq!(bring(&mut db, way, format, old).0, count);
    written_by_0_0_2(db)
}

fn of_amount(db: &Database, cents: i64) -> Vec<&Transaction> {
    db.transactions.iter().filter(|tx| tx.amount.minor() == cents).collect()
}

/// A document, and what 0.0.2 stored of it.
type Document = (ImportFormat, &'static [u8], fn() -> Vec<Transaction>);

const DOCUMENTS: [Document; 2] = [(ImportFormat::Mt940, MT940, old_mt940), (ImportFormat::Camt, CAMT, old_camt)];

/// The fixtures are worth something: without knowing how 0.0.2 read, most
/// of them would come in twice.
#[test]
fn these_bookings_read_differently_today() {
    for (format, document, old) in DOCUMENTS {
        let mut db = database();
        bring(&mut db, Way::Sync, format, old());
        let (new, ..) = bring(&mut db, Way::Sync, format, read(document).transactions);
        assert!(new >= 5, "{format:?}: {new}");
    }
}

#[test]
fn nothing_comes_in_twice_whichever_way_it_came_and_comes() {
    for (format, document, old) in DOCUMENTS {
        for (before, again) in WAYS {
            let mut db = stored(before, format, old());
            let entries = read(document).transactions;
            let count = entries.len();
            let before_texts: Vec<Transaction> = db.transactions.iter().map(kept).collect();

            let (new, known, completed) = bring(&mut db, again, format, entries.clone());

            assert_eq!((new, known), (0, count), "{format:?} {before:?} {again:?}");
            assert!(completed > 0);
            let texts: Vec<Transaction> = db.transactions.iter().map(kept).collect();
            assert_eq!(texts, before_texts, "what is stored stays as it was read");

            // Once is enough.
            let completed_once = db.transactions.clone();
            assert_eq!(bring(&mut db, again, format, entries), (0, count, 0));
            assert_eq!(db.transactions, completed_once);
        }
    }
}

/// `tx` without what it may learn: what the user sees in the list, what
/// rules read and what it is recognised by.
fn kept(tx: &Transaction) -> Transaction {
    Transaction {
        extras: Default::default(),
        counterparty_bic: None,
        booking_key: None,
        text_key_extension: None,
        primanota_number: None,
        ..tx.clone()
    }
}

/// What was lost is learned beside the fields, if it is clear whose it is.
#[test]
fn a_lost_text_and_iban_are_learned_beside_the_stored_ones() {
    let mut db = stored(Way::Sync, ImportFormat::Mt940, old_mt940());
    bring(&mut db, Way::Sync, ImportFormat::Mt940, read(MT940).transactions);

    let [rent] = of_amount(&db, -65_000)[..] else { panic!() };
    assert_eq!((rent.purpose.as_str(), rent.counterparty_iban.as_deref()), ("Rent January", None));
    assert_eq!(rent.extras.text(keys::LEARNED_PURPOSE), Some("Rent January\nFlat 7"));
    assert_eq!(rent.extras.text(keys::LEARNED_IBAN), Some(OTHER_IBAN));
    let [wages] = of_amount(&db, 200_000)[..] else { panic!() };
    assert_eq!(wages.purpose_code.as_deref(), Some("SALAWages January"), "rules and the salary detection read it");
    assert_eq!(wages.extras.text(keys::LEARNED_PURPOSE), Some("Wages January"));
    let [bonus] = of_amount(&db, 260_000)[..] else { panic!() };
    assert_eq!(bonus.purpose_code, None, "lost with the BIC it was glued to");
    assert_eq!(bonus.extras.text(keys::LEARNED_PURPOSE), Some("Bonus March"));
    let [garage] = of_amount(&db, -4_500)[..] else { panic!() };
    assert_eq!(garage.extras.text(keys::LEARNED_PURPOSE), None, "nothing of it was lost");
    assert_eq!(garage.extras.text(keys::ACCOUNT_NUMBER), Some("0000000077"));

    let [utility] = of_amount(&db, -8_000)[..] else { panic!() };
    assert_eq!(utility.extras.text(keys::LEARNED_PURPOSE), Some("Referenced"), "also if its reference finds it");

    // Two equal payments, for Tim and for Tom: which is which is lost.
    let club = of_amount(&db, -2_000);
    assert_eq!(club.len(), 2);
    assert!(club.iter().all(|tx| tx.extras.is_empty() && tx.counterparty_bic.is_none()));

    // One has the other's text as it was read then, which the other one
    // may still be: neither learns the other's IBAN or purpose.
    let chess = of_amount(&db, -2_500);
    let stored: Vec<(&str, Option<&str>)> =
        chess.iter().map(|tx| (&*tx.purpose, tx.counterparty_iban.as_deref())).collect();
    assert_eq!(stored, [("", None), ("Dues", None)]);
    assert!(chess.iter().all(|tx| tx.extras.is_empty()));
}

#[test]
fn the_own_side_is_no_longer_the_counterparty_but_what_is_stored_stays() {
    let mut db = stored(Way::File, ImportFormat::Camt, old_camt());
    bring(&mut db, Way::Sync, ImportFormat::Camt, read(CAMT).transactions);

    let [rebooking] = of_amount(&db, 50_000)[..] else { panic!() };
    assert_eq!((&*rebooking.counterparty, rebooking.counterparty_iban.as_deref()), (HOLDER, Some(OWN_IBAN)));
    assert_eq!(rebooking.extras.text(keys::OWN_NAME), Some(HOLDER));
    let [refund] = of_amount(&db, 8_800)[..] else { panic!() };
    assert_eq!(refund.counterparty, HOLDER);
    assert_eq!(refund.extras.text(keys::LEARNED_IBAN), Some(OTHER_IBAN));
}

/// The user changed, moved or deleted bookings, or entered the same by hand.
#[test]
fn what_the_user_did_with_a_booking_doesnt_bring_it_back() {
    for (format, document, old) in DOCUMENTS {
        let mut db = stored(Way::Sync, format, old());
        let elsewhere = db.add_account("Cash", "Wallet".into(), AccountType::Cash, Money::from_minor(0, Currency::EUR));
        let ids: Vec<u64> = db.transactions.iter().map(|tx| tx.id).collect();
        for (index, id) in ids.iter().enumerate() {
            match index % 4 {
                0 => {
                    let tx = db.transaction_mut(*id).unwrap();
                    tx.counterparty = "Renamed".into();
                    tx.purpose = "Mine".into();
                    tx.amount = Money::from_minor(-1, Currency::EUR);
                    tx.booking_date = Date::new(2026, 1, 12).unwrap();
                }
                1 => assert!(db.remove_transaction(*id).unwrap()),
                2 => {
                    let tx = db.transaction(*id).unwrap().clone();
                    db.update_transaction(*id, elsewhere, tx).unwrap();
                }
                _ => {}
            }
        }
        let count = db.transactions.len();

        let entries = read(document).transactions;
        let all = entries.len();
        let (new, known, _) = bring(&mut db, Way::Sync, format, entries);
        // `REF-80` apart: a reference finds it also with another date.
        assert_eq!((new, known), (0, all), "{format:?}");
        assert_eq!(db.transactions.len(), count);
        assert!(db.transactions.iter().filter(|tx| tx.counterparty == "Renamed").all(|tx| tx.purpose == "Mine"));
    }

    let mut db = database();
    let manual = old_mt940().remove(2);
    db.add_transaction(1, manual).unwrap();
    let mut db = written_by_0_0_2(db);
    let rent = read(MT940).transactions.remove(2);
    assert_eq!(bring(&mut db, Way::Sync, ImportFormat::Mt940, vec![rent]).0, 1, "a manual entry is no bank booking");
}

#[test]
fn one_more_equal_payment_is_new() {
    for (document, format, old, cents) in
        [(MT940, ImportFormat::Mt940, old_mt940(), -3_000), (CAMT, ImportFormat::Camt, old_camt(), 310)]
    {
        let mut db = stored(Way::Sync, format, old);
        let mut entries = read(document).transactions;
        let one_more = entries.iter().find(|tx| tx.amount.minor() == cents).unwrap().clone();
        entries.push(one_more);

        let (new, ..) = bring(&mut db, Way::Sync, format, entries.clone());

        assert_eq!((new, of_amount(&db, cents).len()), (1, 3), "{format:?}");
        assert_eq!(bring(&mut db, Way::Sync, format, entries).0, 0);
    }
}

/// An account of this version has nothing to make up for.
#[test]
fn what_this_version_stores_is_recognised_by_its_texts_alone() {
    for (format, document, _) in DOCUMENTS {
        let mut db = database();
        let entries = read(document).transactions;
        let count = entries.len();
        assert_eq!(bring(&mut db, Way::Sync, format, entries.clone()).0, count);
        assert_eq!(bring(&mut db, Way::File, format, entries), (0, count, 0));
        assert!(db.transactions.iter().all(|tx| tx.extras.text(keys::LEARNED_PURPOSE).is_none()));
    }
}
