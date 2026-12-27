/* import/removal/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::reports::{CategoryColor, CategoryPlacement, CategoryRole, TransferMark};
use crate::{
    AccountType, Attachment, AttachmentKind, BlobId, BlobKey, Currency, Date, DuplicateDecisions, ImportFormat,
    ImportPart, ImportRecord, Money, ParsedStatement, Timestamp, TransactionProvenance, TransactionSource,
};

const TODAY: Date = Date::new(2026, 11, 16).unwrap();
const NOW: Timestamp = Timestamp(1_790_000_000);

fn entry(party: &str, minor: i64) -> Transaction {
    Transaction {
        counterparty: party.into(),
        purpose: format!("{party} purpose"),
        amount: Money::from_minor(minor, Currency::EUR),
        booking_date: Date::new(2026, 5, 4).unwrap(),
        provenance: TransactionProvenance {
            source: TransactionSource::FileImport(ImportFormat::Csv),
            ..TransactionProvenance::default()
        },
        ..Transaction::default()
    }
}

fn import(db: &mut Database, account: u64, parties: &[&str]) -> u64 {
    let entries = parties.iter().zip(1..).map(|(party, minor)| entry(party, -minor)).collect();
    let file = ParsedStatement { transactions: entries, ..ParsedStatement::default() };
    let record = ImportRecord { file_name: "export.csv".into(), format: ImportFormat::Csv, profile: None };
    let part = ImportPart { position: 0, statement: &file, account_id: account };
    db.import_file(&record, &[part], &DuplicateDecisions::default(), TODAY, NOW).batch.unwrap()
}

fn setup() -> (Database, u64) {
    let mut db = Database::default();
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    (db, account)
}

fn id_of(db: &Database, party: &str) -> u64 {
    db.transactions.iter().find(|tx| tx.counterparty == party).unwrap().id
}

fn parties(db: &Database) -> Vec<&str> {
    db.transactions.iter().map(|tx| tx.counterparty.as_str()).collect()
}

#[test]
fn only_that_import_s_unchanged_transactions_go_and_the_record_with_them() {
    let (mut db, account) = setup();
    db.add_transaction(account, Transaction { counterparty: "By hand".into(), ..Transaction::default() }).unwrap();
    let first = import(&mut db, account, &["A", "B"]);
    let second = import(&mut db, account, &["C"]);

    let removal = db.remove_import(first).unwrap().unwrap();

    assert_eq!(removal.removed.len(), 2);
    assert_eq!(removal.kept(), 0);
    assert_eq!(parties(&db), ["By hand", "C"]);
    assert!(db.import_batch(first).is_none(), "nothing of it is left");
    assert!(db.import_batch(second).is_some());
}

#[test]
fn what_the_user_worked_on_stays() {
    let (mut db, account) = setup();
    let other = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
    let names = ["edited", "category", "transfer", "comment", "reviewed", "attachment", "moved", "renamed", "plain"];
    let batch = import(&mut db, account, &names);
    let [edited, attachment, moved, plain] = ["edited", "attachment", "moved", "plain"].map(|name| id_of(&db, name));
    let mut changed = db.transaction(edited).unwrap().clone();
    changed.value_date = Some(Date::new(2026, 5, 5).unwrap());
    db.update_transaction(edited, account, changed).unwrap();
    let category =
        db.add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Pets", CategoryColor::Brown).unwrap();
    let marks = [
        ("category", &(|tx: &mut Transaction| tx.category_id = Some(category)) as &dyn Fn(&mut Transaction)),
        ("transfer", &|tx| tx.transfer = Some(TransferMark::NotTransfer)),
        ("comment", &|tx| tx.comment = Some("mine".into())),
        ("reviewed", &|tx| tx.checkmark = true),
        // Not through `update_transaction`: seen by its content.
        ("renamed", &|tx| tx.counterparty = "Renamed by hand".into()),
    ];
    for (name, mark) in marks {
        let id = id_of(&db, name);
        mark(db.transaction_mut(id).unwrap());
    }
    db.attachments.push(Attachment {
        id: 1,
        kind: AttachmentKind::Receipt,
        account_id: None,
        transaction_id: Some(attachment),
        file_name: "receipt.pdf".into(),
        media_type: "application/pdf".into(),
        size: 1,
        content_hash: [0; 32],
        blob_id: BlobId([0; 16]),
        blob_key: BlobKey::from_bytes(&[0; 32]),
        statement: None,
        created_at: Timestamp(0),
    });
    // Not through `update_transaction` either: seen by the account.
    db.transaction_mut(moved).unwrap().account_id = other;

    let preview = db.import_removal(batch).unwrap();
    let removal = db.remove_import(batch).unwrap().unwrap();

    assert_eq!(removal, preview, "the preview says what it does");
    assert_eq!(removal.removed, [plain]);
    assert_eq!(removal.changed.len(), names.len() - 1);
    let mut kept = parties(&db);
    kept.sort_unstable();
    let mut expected: Vec<&str> = names.iter().copied().filter(|name| *name != "plain").collect();
    expected.iter_mut().filter(|name| **name == "renamed").for_each(|name| *name = "Renamed by hand");
    expected.sort_unstable();
    assert_eq!(kept, expected);
    assert!(db.import_batch(batch).is_some(), "its kept transactions still name it");
}

/// Only a booking of the bank's that was deleted may be the last copy: not a
/// pending entry, nor one of a file, which can be imported again.
#[test]
fn only_a_deleted_booking_of_the_bank_keeps_an_entry() {
    let bank = TransactionSource::BankSync { connection_id: 1 };
    let file = TransactionSource::FileImport(ImportFormat::Csv);
    let cases = [(bank, true, 0, 1), (bank, true, 14, 1), (bank, true, 15, 0), (bank, false, 0, 0), (file, true, 0, 0)];
    for (source, booked, days, kept) in cases {
        let (mut db, account) = setup();
        let batch = import(&mut db, account, &["Kiosk"]);
        let kiosk = db.transaction(id_of(&db, "Kiosk")).unwrap();
        let deleted = crate::DismissedBooking {
            account_id: account,
            booking_date: kiosk.booking_date.add_days(days),
            amount: kiosk.amount,
            booked,
            bank_ref: None,
            fingerprint: None,
            source,
            cross_keys: Vec::new(),
        };
        db.dismissed_bookings.push(deleted);

        let removal = db.import_removal(batch).unwrap();

        assert_eq!((removal.bank_copy_deleted.len(), removal.removed.len()), (kept, 1 - kept));
        assert_eq!(removal.kept(), kept);
        db.dismissed_bookings[0].account_id = account + 1;
        assert_eq!(db.import_removal(batch).unwrap().removed.len(), 1, "another account's");
    }
}

#[test]
fn what_the_bank_reported_since_stays() {
    let (mut db, account) = setup();
    let batch = import(&mut db, account, &["Verein", "Kiosk"]);
    let verein = id_of(&db, "Verein");
    db.transaction_mut(verein).unwrap().provenance.import_batch =
        Some(crate::ImportedIn { reported_by_bank: true, ..crate::ImportedIn::new(batch) });

    let removal = db.remove_import(batch).unwrap().unwrap();

    assert_eq!((removal.reported_by_bank, removal.changed.len(), removal.removed.len()), (vec![verein], 0, 1));
    assert_eq!(parties(&db), ["Verein"]);
}

#[test]
fn removed_entries_are_not_remembered_so_the_file_can_be_imported_again() {
    let (mut db, account) = setup();
    let batch = import(&mut db, account, &["A", "B"]);
    db.remove_import(batch).unwrap();

    assert!(db.dismissed_bookings.is_empty());
    let again = import(&mut db, account, &["A", "B"]);
    assert_eq!(parties(&db), ["A", "B"]);
    assert_eq!(db.import_batch(again).unwrap().counts.added, 2);
}

#[test]
fn links_to_removed_transactions_go_with_them() {
    let (mut db, account) = setup();
    let batch = import(&mut db, account, &["A"]);
    let a = id_of(&db, "A");
    let mut order = crate::PaymentOrder::sample(1, crate::PaymentOrderKind::Transfer, None, Vec::new());
    order.set_account_for_tests(account);
    order.set_matched_for_tests(Some(a));
    db.payment_orders.push(order);
    db.raise_counters_behind();

    db.remove_import(batch).unwrap();

    assert_eq!(db.payment_orders[0].matched_transaction_id(), None);
    assert!(db.consistency_report().is_clean(), "{:?}", db.consistency_report());
}

#[test]
fn an_import_can_be_removed_after_the_database_was_saved_and_opened_again() {
    let (mut db, account) = setup();
    let batch = import(&mut db, account, &["A", "B"]);
    let edited = id_of(&db, "B");
    let mut tx = db.transaction(edited).unwrap().clone();
    tx.purpose = "my words".into();
    db.update_transaction(edited, account, tx).unwrap();

    let encoded = crate::schema::encode(&db).unwrap();
    let mut reopened = crate::schema::decode(crate::schema::CURRENT_VERSION, &encoded).unwrap();
    let removal = reopened.remove_import(batch).unwrap().unwrap();

    assert_eq!((removal.removed.len(), removal.changed, removal.reported_by_bank), (1, vec![edited], vec![]));
    assert_eq!(parties(&reopened), ["B"]);
}

#[test]
fn an_unknown_import_is_none_and_changes_nothing() {
    let (mut db, account) = setup();
    import(&mut db, account, &["A"]);
    let before = db.clone();
    assert_eq!(db.import_removal(42), None);
    assert_eq!(db.remove_import(42), Ok(None));
    assert_eq!(db, before);
}

#[test]
fn an_import_that_added_nothing_goes_from_the_history_when_removed() {
    let (mut db, account) = setup();
    import(&mut db, account, &["A"]);
    let empty = import(&mut db, account, &["A"]);
    assert_eq!(db.remove_import(empty).unwrap().unwrap(), ImportRemoval::default());
    assert!(db.import_batch(empty).is_none());
    assert_eq!(parties(&db), ["A"]);
}

/// The import `first` of "A" and "B" into `account`, and a later import of
/// the same file, which holds both too.
fn imported_twice() -> (Database, u64, u64, u64) {
    let (mut db, account) = setup();
    let first = import(&mut db, account, &["A", "B"]);
    let second = import(&mut db, account, &["A", "B"]);
    (db, account, first, second)
}

#[test]
fn a_booking_a_later_import_holds_too_is_handed_over_to_it() {
    let (mut db, _, first, second) = imported_twice();
    let ids: Vec<u64> = db.transactions.iter().map(|tx| tx.id).collect();

    let removal = db.remove_import(first).unwrap().unwrap();

    assert_eq!((removal.kept(), removal.removed.len(), removal.also_imported), (2, 0, ids.clone()));
    assert_eq!(parties(&db), ["A", "B"]);
    assert!(db.transactions.iter().all(|tx| tx.provenance.import_batch == Some(crate::ImportedIn::new(second))));
    assert!(db.import_batch(first).is_none(), "nothing names it any more");
    assert_eq!(db.transactions_of_import(second), 2);
    assert_eq!(db.remove_import(second).unwrap().unwrap().removed, ids, "then they go with that one");
    assert!(db.transactions.is_empty());
}

#[test]
fn a_later_import_that_is_gone_holds_nothing() {
    let (mut db, _, first, second) = imported_twice();
    db.remove_import(second).unwrap();
    let removal = db.remove_import(first).unwrap().unwrap();
    assert_eq!((removal.removed.len(), removal.also_imported.len()), (2, 0));
    assert!(db.transactions.is_empty());
}

#[test]
fn a_booking_marked_as_a_recurring_payment_stays() {
    let (mut db, account) = setup();
    let batch = import(&mut db, account, &["Gym", "Kiosk"]);
    let gym = id_of(&db, "Gym");
    let key = crate::reports::SeriesKey {
        payee: crate::reports::PayeeKey::Name("gym".into()),
        direction: crate::reports::Direction::Out,
        amount: Money::from_minor(1, Currency::EUR),
    };
    db.report_settings.manual_recurring.push(crate::reports::ManualRecurring {
        key,
        cadence: crate::reports::Cadence::Monthly,
        next: None,
        transaction: gym,
        earlier: vec![],
    });

    let removal = db.remove_import(batch).unwrap().unwrap();

    assert_eq!((removal.changed, removal.removed.len()), (vec![gym], 1));
}

/// Three imports of the same file "A", "B": the first brings them in, the
/// later two hold them too.
fn imported_three_times() -> (Database, [u64; 3]) {
    let (mut db, account) = setup();
    let batches = [(); 3].map(|()| import(&mut db, account, &["A", "B"]));
    (db, batches)
}

fn holders(ids: &[u64]) -> Vec<std::num::NonZeroU64> {
    ids.iter().map(|&id| std::num::NonZeroU64::new(id).unwrap()).collect()
}

fn memberships(db: &Database) -> Vec<Option<crate::ImportedIn>> {
    db.transactions.iter().map(|tx| tx.provenance.import_batch.clone()).collect()
}

#[test]
fn every_later_holder_is_kept_and_the_first_live_one_takes_over() {
    let (mut db, [a, b, c]) = imported_three_times();
    let held = |batch, later: &[u64]| Some(crate::ImportedIn::handed_over(batch, holders(later)));
    assert_eq!(memberships(&db), [held(a, &[b, c]), held(a, &[b, c])]);

    db.remove_import(a).unwrap();
    assert_eq!(memberships(&db), [held(b, &[c]), held(b, &[c])]);
    db.remove_import(b).unwrap();
    assert_eq!(memberships(&db), [held(c, &[]), held(c, &[])]);
    assert_eq!(db.remove_import(c).unwrap().unwrap().removed.len(), 2);
    assert!(db.transactions.is_empty() && db.import_batches().is_empty());
}

#[test]
fn removing_a_middle_holder_first_hands_over_to_the_last() {
    let (mut db, [a, b, c]) = imported_three_times();

    let middle = db.remove_import(b).unwrap().unwrap();
    assert_eq!(middle, ImportRemoval::default(), "nothing was the middle one's");
    assert!(db.import_batch(b).is_none());
    let removal = db.remove_import(a).unwrap().unwrap();

    assert_eq!((removal.removed.len(), removal.also_imported.len()), (0, 2));
    let held = Some(crate::ImportedIn::handed_over(c, Vec::new()));
    assert_eq!(memberships(&db), [held.clone(), held]);
}

#[test]
fn a_full_list_of_holders_takes_a_new_one_only_for_one_that_is_gone() {
    let (mut db, account) = setup();
    let first = import(&mut db, account, &["A"]);
    let later: Vec<u64> = (0..crate::ImportedIn::MAX_HOLDERS).map(|_| import(&mut db, account, &["A"])).collect();
    let one_more = import(&mut db, account, &["A"]);
    assert_eq!(memberships(&db), [Some(crate::ImportedIn::handed_over(first, holders(&later)))]);
    assert!(db.import_batch(one_more).is_some(), "recorded, just not noted");

    db.remove_import(later[1]).unwrap();
    let newest = import(&mut db, account, &["A"]);

    let mut expected = later.clone();
    expected.remove(1);
    expected.push(newest);
    assert_eq!(memberships(&db), [Some(crate::ImportedIn::handed_over(first, holders(&expected)))]);
}

#[test]
fn an_import_only_a_later_holder_list_names_keeps_its_id() {
    let (mut db, [a, b, _]) = imported_three_times();
    db.remove_import(b).unwrap();
    // Only `a`'s transactions still name `b`, as a holder.
    db.import_batches.retain(|recorded| recorded.id == a);
    db.next_ids.import_batch = 0;

    let next = db.record_import_batch(NOW, "x.csv", ImportFormat::Csv, None, vec![], crate::ImportCounts::default());

    assert!(next > b, "{next} would make {b}'s holders name it");
}

#[test]
fn an_import_holds_a_booking_once_however_many_of_its_statements_have_it() {
    let (mut db, account) = setup();
    let first = import(&mut db, account, &["A"]);
    // Two daily statements of one file that both list the booking.
    let file = ParsedStatement { transactions: vec![entry("A", -1)], ..ParsedStatement::default() };
    let record = ImportRecord { file_name: "days.csv".into(), format: ImportFormat::Csv, profile: None };
    let parts = [0, 1].map(|position| ImportPart { position, statement: &file, account_id: account });
    let second = db.import_file(&record, &parts, &DuplicateDecisions::default(), TODAY, NOW).batch.unwrap();

    assert_eq!(memberships(&db), [Some(crate::ImportedIn::handed_over(first, holders(&[second])))]);
}
