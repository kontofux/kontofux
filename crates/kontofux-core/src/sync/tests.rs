/* sync/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::{
    AccountType, Attachment, AttachmentKind, BackendId, BankAccount, BlobId, BlobKey, BookingStatus, ConnectionKind,
    Currency, FinTsPinTan, LinkDecision, ParsedStatement, TransactionProvenance,
};

const CONNECTION: u64 = 1;

/// The day imports in these tests happen.
const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn usd(minor: i64) -> Money {
    Money::from_minor(minor, Currency::new("USD").unwrap())
}

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

/// A database with one EUR account (balance 1.00) linked to connection 1.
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
    assert_eq!(connection, CONNECTION);
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(100));
    let remote = BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(CONNECTION, &[(remote, LinkDecision::Link(account))]).unwrap();
    (db, account)
}

fn booked(counterparty: &str, minor: i64, date: Date, bank_ref: Option<&str>) -> Transaction {
    Transaction {
        counterparty: counterparty.into(),
        purpose: format!("{counterparty} purpose"),
        amount: eur(minor),
        booking_date: date,
        status: BookingStatus::Booked,
        provenance: TransactionProvenance { bank_ref: bank_ref.map(Into::into), ..TransactionProvenance::default() },
        ..Transaction::default()
    }
}

fn pending(counterparty: &str, minor: i64, date: Date) -> Transaction {
    Transaction { status: BookingStatus::Pending, purpose: "pending".into(), ..booked(counterparty, minor, date, None) }
}

fn batch(account_id: u64, entries: Vec<Transaction>) -> SyncBatch {
    SyncBatch {
        connection_id: CONNECTION,
        account_id,
        fetched_at: Timestamp(1_000),
        fetched_on: day(20),
        booked_balance: Some(SyncBalance { amount: eur(50_000), date: Some(day(20)) }),
        available_balance: Some(SyncBalance { amount: eur(45_000), date: Some(day(20)) }),
        balance_details: crate::BankExtras::default(),
        statements: Vec::new(),
        transactions: Some(SyncedTransactions {
            from: day(10),
            to: day(20),
            entries,
            complete: true,
            pending: PendingReport::WithBooked,
            pending_list_failure: None,
            unreadable: false,
        }),
        holdings: None,
        security_movements: None,
        movements_need_tan: None,
    }
}

fn of_account(db: &Database, account_id: u64) -> Vec<&Transaction> {
    db.transactions.iter().filter(|tx| tx.account_id == account_id).collect()
}

fn find<'a>(db: &'a Database, counterparty: &str) -> Vec<&'a Transaction> {
    db.transactions.iter().filter(|tx| tx.counterparty == counterparty).collect()
}

// -- New transactions and duplicates ------------------------------------------

/// An account holds one currency: an entry in another (a backend's error,
/// or an account linked without knowing the bank's currency) is never
/// stored, booked or pending, and is counted.
#[test]
fn entries_in_another_currency_are_left_out_and_counted() {
    let (mut db, account) = setup();
    let foreign = Transaction { amount: usd(-1_000), ..booked("Abroad", 0, day(12), Some("R1")) };
    let foreign_pending = Transaction { amount: usd(-500), ..pending("Abroad pending", 0, day(19)) };
    let entries = vec![foreign, foreign_pending, booked("Shop", -1_000, day(13), Some("R2"))];

    let summary = db.apply_sync_batch(batch(account, entries)).unwrap();

    assert_eq!((summary.other_currency, summary.new_transactions), (2, 1));
    assert!(find(&db, "Abroad").is_empty() && find(&db, "Abroad pending").is_empty());
    assert!(of_account(&db, account).iter().all(|tx| tx.amount.currency() == Currency::EUR));
}

#[test]
fn a_first_sync_stores_everything_with_its_provenance() {
    let (mut db, account) = setup();
    let entries = vec![booked("Shop", -1_000, day(12), Some("R1")), pending("Cafe", -420, day(19))];

    let summary = db.apply_sync_batch(batch(account, entries)).unwrap();

    assert_eq!(summary, SyncSummary { new_transactions: 2, balance: BalanceUpdate::Updated, ..SyncSummary::default() });
    let stored = of_account(&db, account);
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().all(|tx| tx.provenance.source == TransactionSource::BankSync { connection_id: CONNECTION }));
    assert!(stored.iter().all(|tx| tx.provenance.fingerprint.is_some()));
    assert_eq!(find(&db, "Shop")[0].provenance.bank_ref.as_deref(), Some("R1"));
    assert!(!find(&db, "Cafe")[0].status.is_booked());
    let ids: HashSet<u64> = stored.iter().map(|tx| tx.id).collect();
    assert_eq!(ids.len(), 2, "every transaction gets its own id");
}

#[test]
fn syncing_the_same_data_again_changes_nothing() {
    let (mut db, account) = setup();
    let entries = vec![booked("Shop", -1_000, day(12), Some("R1")), booked("Rent", -80_000, day(11), None)];
    db.apply_sync_batch(batch(account, entries.clone())).unwrap();
    let before = db.transactions.clone();

    let summary = db.apply_sync_batch(batch(account, entries)).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
    assert_eq!(db.transactions, before);
}

#[test]
fn an_overlapping_sync_adds_only_the_new_bookings() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("A", -1, day(10), Some("R1")), booked("B", -2, day(11), None)]))
        .unwrap();

    let summary = db
        .apply_sync_batch(batch(
            account,
            vec![booked("B", -2, day(11), None), booked("C", -3, day(15), Some("R3")), booked("D", -4, day(16), None)],
        ))
        .unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (2, 1));
    assert_eq!(of_account(&db, account).len(), 4);
}

#[test]
fn identical_bookings_are_neither_merged_nor_duplicated() {
    let (mut db, account) = setup();
    let coffee = || booked("Coffee", -420, day(12), None);
    db.apply_sync_batch(batch(account, vec![coffee(), coffee()])).unwrap();
    assert_eq!(find(&db, "Coffee").len(), 2);

    db.apply_sync_batch(batch(account, vec![coffee(), coffee()])).unwrap();
    assert_eq!(find(&db, "Coffee").len(), 2);

    let summary = db.apply_sync_batch(batch(account, vec![coffee(), coffee(), coffee()])).unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates), (1, 2));
    assert_eq!(find(&db, "Coffee").len(), 3);
}

#[test]
fn a_known_bank_reference_wins_over_changed_content() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("R1"))])).unwrap();
    let corrected = Transaction { purpose: "corrected text".into(), ..booked("Shop", -1_000, day(12), Some("R1")) };

    let summary = db.apply_sync_batch(batch(account, vec![corrected])).unwrap();

    assert_eq!(summary.duplicates, 1);
    assert_eq!(find(&db, "Shop")[0].purpose, "Shop purpose");
}

/// Regression: a bank reference alone used to discard every later booking
/// that reused it (e.g. a per-statement entry number).
#[test]
fn a_reused_reference_does_not_hide_a_different_booking() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("7"))])).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![booked("Kiosk", -250, day(15), Some("7"))])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (1, 0));
    assert_eq!((find(&db, "Shop").len(), find(&db, "Kiosk").len()), (1, 1));
}

#[test]
fn bookings_sharing_a_reference_are_each_recognised_on_a_resync() {
    let (mut db, account) = setup();
    let entries = || vec![booked("Shop", -1_000, day(12), Some("7")), booked("Kiosk", -250, day(15), Some("8"))];
    db.apply_sync_batch(batch(account, vec![booked("Kiosk", -250, day(15), Some("7"))])).unwrap();
    db.apply_sync_batch(batch(account, entries())).unwrap();
    let stored = of_account(&db, account).len();

    let summary = db.apply_sync_batch(batch(account, entries())).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
    assert_eq!(of_account(&db, account).len(), stored);
}

#[test]
fn a_resync_recognises_a_booking_whose_date_and_amount_the_user_edited() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("R1"))])).unwrap();
    let id = find(&db, "Shop")[0].id;
    let edited = db.transaction_mut(id).unwrap();
    edited.amount = eur(-1_100);
    edited.booking_date = day(13);

    let summary = db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("R1"))])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    assert_eq!(find(&db, "Shop").len(), 1);
}

#[test]
fn equal_references_from_a_file_and_the_bank_for_different_bookings_keep_both() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("7"))])).unwrap();

    let summary = db.import_transactions(
        &file_statement(vec![booked("Kiosk", -250, day(14), Some("7"))]),
        account,
        IMPORT_DAY,
        crate::Timestamp(0),
    );

    assert_eq!((summary.imported, summary.skipped_duplicates), (1, 0));
    assert_eq!((find(&db, "Shop").len(), find(&db, "Kiosk").len()), (1, 1));
}

#[test]
fn identical_bookings_with_their_own_references_stay_apart_in_any_order() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Coffee", -420, day(12), Some("R1"))])).unwrap();

    // The bank now lists a second, identical booking first.
    let summary = db
        .apply_sync_batch(batch(
            account,
            vec![booked("Coffee", -420, day(12), Some("R2")), booked("Coffee", -420, day(12), Some("R1"))],
        ))
        .unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (1, 1));
    let mut refs: Vec<_> = find(&db, "Coffee").iter().map(|tx| tx.provenance.bank_ref.clone().unwrap()).collect();
    refs.sort();
    assert_eq!(refs, ["R1", "R2"]);
}

#[test]
fn a_booking_stored_without_reference_is_recognised_when_it_comes_with_one() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), None)])).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("R9"))])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
}

#[test]
fn placeholder_references_are_not_references() {
    let (mut db, account) = setup();
    let entries = || {
        vec![
            booked("A", -1, day(12), Some("NONREF")),
            booked("B", -2, day(12), Some(" notprovided ")),
            booked("C", -3, day(12), Some("  ")),
        ]
    };
    let summary = db.apply_sync_batch(batch(account, entries())).unwrap();
    assert_eq!(summary.new_transactions, 3, "a shared placeholder must not merge bookings");
    assert!(db.transactions.iter().all(|tx| tx.provenance.bank_ref.is_none()));

    assert_eq!(db.apply_sync_batch(batch(account, entries())).unwrap().duplicates, 3);
}

#[test]
fn references_used_twice_in_one_batch_are_not_trusted() {
    let (mut db, account) = setup();
    let entries = || vec![booked("A", -1, day(12), Some("SAME")), booked("B", -2, day(13), Some("SAME"))];

    assert_eq!(db.apply_sync_batch(batch(account, entries())).unwrap().new_transactions, 2);
    assert_eq!(db.apply_sync_batch(batch(account, entries())).unwrap().duplicates, 2);
    assert_eq!(of_account(&db, account).len(), 2);
}

#[test]
fn manual_transactions_are_never_touched_or_matched() {
    let (mut db, account) = setup();
    let manual_pending = Transaction { status: BookingStatus::Pending, ..booked("Manual", -500, day(15), None) };
    db.add_transaction(account, manual_pending).unwrap();
    db.add_transaction(account, booked("Shop", -1_000, day(12), None)).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), None)])).unwrap();

    assert_eq!(summary.new_transactions, 1, "a manual entry is no bank booking");
    assert_eq!(find(&db, "Manual").len(), 1);
    assert_eq!(find(&db, "Shop").len(), 2);
}

#[test]
fn user_edits_survive_a_resync() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), None)])).unwrap();
    let id = find(&db, "Shop")[0].id;
    let tx = db.transaction_mut(id).unwrap();
    tx.category_id = Some(7);
    tx.comment = Some("mine".into());
    tx.checkmark = true;
    tx.counterparty = "My Shop".into();
    tx.purpose = "renamed".into();
    let edited = db.transaction(id).unwrap().clone();

    let summary = db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), None)])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    assert_eq!(db.transaction(id), Some(&edited));
    assert_eq!(of_account(&db, account).len(), 1);
}

#[test]
fn user_fields_in_fetched_entries_are_ignored() {
    let (mut db, account) = setup();
    let entry = Transaction {
        category_id: Some(3),
        transfer: Some(crate::reports::TransferMark::Transfer),
        comment: Some("x".into()),
        checkmark: true,
        ..pending("A", -1, day(15))
    };
    db.apply_sync_batch(batch(account, vec![entry])).unwrap();
    let stored = find(&db, "A")[0];
    assert_eq!((stored.category_id, stored.comment.as_deref(), stored.checkmark), (None, None, false));
    assert_eq!(stored.transfer, None);
}

// -- Pending entries ------------------------------------------------------------

#[test]
fn pending_entries_are_replaced_on_every_sync() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19)), pending("Kiosk", -100, day(19))])).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();

    assert_eq!((summary.new_transactions, summary.updated_pending, summary.removed_pending), (0, 1, 1), "{summary:?}");
    assert_eq!(find(&db, "Cafe").len(), 1);
    assert!(find(&db, "Kiosk").is_empty());
}

/// A future entry (on the bank's books for a later date) is provisional
/// like a pending one: kept as future, replaced by the next sync,
/// superseded by its booking.
#[test]
fn future_entries_are_provisional_like_pending_ones() {
    let (mut db, account) = setup();
    let future = |counterparty| Transaction { status: BookingStatus::Future, ..pending(counterparty, -5_000, day(20)) };
    db.apply_sync_batch(batch(account, vec![future("Insurance"), future("Gym")])).unwrap();
    assert_eq!(find(&db, "Insurance")[0].status, BookingStatus::Future);

    let booking = Transaction { purpose: "pending".into(), ..booked("Insurance", -5_000, day(20), Some("B9")) };
    let summary = db.apply_sync_batch(batch(account, vec![booking])).unwrap();

    assert_eq!((summary.new_transactions, summary.updated_pending, summary.removed_pending), (0, 1, 1), "{summary:?}");
    let insurance = find(&db, "Insurance");
    assert_eq!(insurance.len(), 1);
    assert_eq!(insurance[0].status, BookingStatus::Booked);
    assert!(find(&db, "Gym").is_empty());
}

/// `entries` as an incomplete report of the bank.
fn incomplete(account_id: u64, entries: Vec<Transaction>) -> SyncBatch {
    let mut batch = batch(account_id, entries);
    if let Some(transactions) = &mut batch.transactions {
        transactions.complete = false;
    }
    batch
}

#[test]
fn an_incomplete_report_adds_its_bookings_and_leaves_pending_entries_alone() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();

    let entries = vec![booked("Shop", -1_000, day(12), Some("R1")), pending("Kiosk", -100, day(19))];
    let summary = db.apply_sync_batch(incomplete(account, entries)).unwrap();

    assert_eq!((summary.new_transactions, summary.removed_pending), (1, 0), "{summary:?}");
    assert_eq!(find(&db, "Shop").len(), 1);
    assert_eq!(find(&db, "Cafe").len(), 1, "not replaced by a report that may lack it");
    assert!(find(&db, "Kiosk").is_empty(), "nor are its own pending entries taken");
}

#[test]
fn an_incomplete_report_does_not_count_as_synced() {
    let (mut db, account) = setup();

    db.apply_sync_batch(incomplete(account, vec![booked("Shop", -1_000, day(12), None)])).unwrap();

    let link = db.account_links.iter().find(|link| link.account_id == account).unwrap();
    assert_eq!(link.synced_through, None, "the next sync covers the range again");
    assert_eq!(link.last_sync, Some(Timestamp(1_000)));
}

#[test]
fn a_pending_entry_that_gets_booked_is_not_duplicated_and_keeps_the_users_changes() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(18))])).unwrap();
    let id = find(&db, "Cafe")[0].id;
    db.transaction_mut(id).unwrap().category_id = Some(5);
    db.transaction_mut(id).unwrap().comment = Some("with Anna".into());
    db.transaction_mut(id).unwrap().transfer = Some(crate::reports::TransferMark::NotTransfer);
    db.attachments.push(Attachment {
        id: 1,
        kind: AttachmentKind::Receipt,
        account_id: None,
        transaction_id: Some(id),
        file_name: "receipt.pdf".into(),
        media_type: "application/pdf".into(),
        size: 1,
        content_hash: [0; 32],
        blob_id: BlobId([0; 16]),
        blob_key: BlobKey::from_bytes(&[0; 32]),
        statement: None,
        created_at: Timestamp(0),
    });

    // Booked two days later with the bank's final text.
    let booking = Transaction { purpose: "CARD 1234 CAFE".into(), ..booked("Cafe", -420, day(20), Some("B1")) };
    let summary = db.apply_sync_batch(batch(account, vec![booking])).unwrap();

    assert_eq!((summary.new_transactions, summary.updated_pending, summary.kept_pending), (0, 1, 0));
    let cafe = find(&db, "Cafe");
    assert_eq!(cafe.len(), 1);
    assert!(cafe[0].status.is_booked());
    assert_eq!((cafe[0].category_id, cafe[0].comment.as_deref()), (Some(5), Some("with Anna")));
    assert_eq!(cafe[0].transfer, Some(crate::reports::TransferMark::NotTransfer));
    assert_eq!(db.attachments[0].transaction_id, Some(cafe[0].id));
}

#[test]
fn a_booking_takes_over_the_depot_link_and_rejection_of_its_pending_entry() {
    use crate::depot::{EntryDraft, EntryKind, PaymentLink, SecurityDraft, Trade};
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Broker", -10_000, day(18)), pending("Fund", -5_000, day(18))]))
        .unwrap();
    let (paid, rejected) = (find(&db, "Broker")[0].id, find(&db, "Fund")[0].id);
    let depot = db.add_account("Broker", "Depot".into(), AccountType::Depot, eur(0));
    let security = db
        .add_security(SecurityDraft {
            isin: None,
            wkn: None,
            name: "Example Share".into(),
            currency: None,
            quantity_kind: crate::QuantityKind::Units,
            kind: None,
        })
        .unwrap();
    let trade = Trade {
        quantity: crate::Quantity { kind: crate::QuantityKind::Units, value: crate::Decimal::from_integer(1).unwrap() },
        price: None,
        settlement: Some(eur(10_000)),
        fees: None,
        taxes: None,
    };
    let draft = EntryDraft {
        security_id: security,
        date: day(17),
        settlement_date: None,
        kind: EntryKind::Buy(trade),
        payment: PaymentLink::Chosen(paid),
        note: None,
    };
    let entry = db.add_security_entry(depot, draft).unwrap();
    db.reject_depot_payment(depot, rejected).unwrap();

    let bookings = vec![booked("Broker", -10_000, day(19), Some("B1")), booked("Fund", -5_000, day(19), Some("B2"))];
    db.apply_sync_batch(batch(account, bookings)).unwrap();

    let (broker, fund) = (find(&db, "Broker"), find(&db, "Fund"));
    assert_eq!((broker.len(), fund.len()), (1, 1));
    assert!(broker[0].status.is_booked() && broker[0].id != paid);
    assert_eq!(db.security_entry(entry).unwrap().payment, PaymentLink::Chosen(broker[0].id));
    assert_eq!(db.depot_settings(depot).unwrap().rejected_payments, [fund[0].id]);
}

/// What the user said about a pending entry, and an order that names it,
/// goes on with its booking; it goes if the entry disappears.
#[test]
fn rejections_and_returned_debits_follow_a_pending_entry() {
    use crate::reports::{Direction, PayeeKey, SeriesKey};
    for is_booked in [true, false] {
        let (mut db, account) = setup();
        db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();
        let old = find(&db, "Cafe")[0].id;
        let key = SeriesKey { payee: PayeeKey::Name("cafe".into()), direction: Direction::Out, amount: eur(420) };
        db.reject_continuation(key, old).unwrap();
        let debit = crate::ReturnedDebit {
            transaction: Some(old),
            booked_on: day(19),
            booked_time: None,
            bank_id: None,
            transaction_code: None,
            mandate_reference: None,
            creditor_id: None,
            reason: None,
            details: crate::BankExtras::default(),
        };
        let history = vec![crate::PaymentOrderEvent { at: Timestamp(0), state: crate::PaymentOrderState::Accepted }];
        let mut order =
            crate::PaymentOrder::sample(1, crate::PaymentOrderKind::DirectDebitReturn(debit), None, history);
        order.set_account_for_tests(account);
        order.set_matched_for_tests(None);
        db.payment_orders.push(order);

        let entries = if is_booked { vec![booked("Cafe", -420, day(20), Some("R9"))] } else { vec![] };
        db.apply_sync_batch(batch(account, entries)).unwrap();

        let new = find(&db, "Cafe").first().map(|tx| tx.id);
        assert_eq!(new.is_some(), is_booked);
        assert_ne!(new, Some(old));
        let rejected = &db.report_settings.rejected_continuations;
        assert_eq!(rejected.first().map(|rejected| rejected.transaction), new);
        assert_eq!(db.payment_orders[0].returned_transaction(), new);
        assert_eq!(db.consistency_report().total(), 1, "only the counter of the order added by hand");
    }
}

#[test]
fn a_card_payment_booked_with_a_tip_inherits_the_pending_entrys_category() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Restaurant", -4_000, day(17))])).unwrap();
    let id = find(&db, "Restaurant")[0].id;
    db.transaction_mut(id).unwrap().category_id = Some(9);

    db.apply_sync_batch(batch(account, vec![booked("Restaurant", -4_600, day(19), None)])).unwrap();

    let restaurant = find(&db, "Restaurant");
    assert_eq!(restaurant.len(), 1);
    assert_eq!((restaurant[0].amount, restaurant[0].category_id), (eur(-4_600), Some(9)));
}

#[test]
fn an_edited_pending_entry_without_a_clear_successor_is_kept() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Restaurant", -4_000, day(17))])).unwrap();
    let id = find(&db, "Restaurant")[0].id;
    db.transaction_mut(id).unwrap().checkmark = true;

    // Two bookings at the same place with other amounts: ambiguous.
    let summary = db
        .apply_sync_batch(batch(
            account,
            vec![booked("Restaurant", -4_600, day(19), None), booked("Restaurant", -1_200, day(19), None)],
        ))
        .unwrap();

    assert_eq!((summary.new_transactions, summary.kept_pending, summary.removed_pending), (2, 1, 0));
    let kept = db.transaction(id).unwrap();
    assert!(!kept.status.is_booked() && kept.checkmark);
}

#[test]
fn an_unedited_pending_entry_the_bank_dropped_disappears() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Hotel", -20_000, day(15))])).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![])).unwrap();

    assert_eq!(summary.removed_pending, 1);
    assert!(find(&db, "Hotel").is_empty());
}

#[test]
fn pending_entries_before_the_range_stay_unless_a_booking_supersedes_them() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(
        account,
        vec![
            Transaction { provenance: ref_provenance("P1"), ..pending("Old", -100, day(2)) },
            pending("Older", -200, day(1)),
        ],
    ))
    .unwrap();

    // The next sync starts on the 10th; the bank now books "Old" with the
    // pending entry's reference.
    db.apply_sync_batch(batch(account, vec![booked("Old", -100, day(11), Some("P1"))])).unwrap();

    let old = find(&db, "Old");
    assert_eq!(old.len(), 1);
    assert!(old[0].status.is_booked());
    assert_eq!(find(&db, "Older").len(), 1, "outside the range and not superseded");
}

#[test]
fn a_booking_far_from_a_pending_entry_does_not_supersede_it_by_reference() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(
        account,
        vec![Transaction { provenance: ref_provenance("P1"), ..pending("Old", -100, day(1)) }],
    ))
    .unwrap();

    // The next sync starts on the 10th; the bank reuses the reference for
    // an unrelated booking more than two weeks later.
    db.apply_sync_batch(batch(account, vec![booked("Other", -5_000, day(19), Some("P1"))])).unwrap();

    let old = find(&db, "Old");
    assert_eq!(old.len(), 1);
    assert!(!old[0].status.is_booked());
    assert_eq!(find(&db, "Other").len(), 1);
}

fn ref_provenance(bank_ref: &str) -> TransactionProvenance {
    TransactionProvenance { bank_ref: Some(bank_ref.into()), ..TransactionProvenance::default() }
}

#[test]
fn a_pending_entry_identical_to_a_booking_is_its_own_entry() {
    let (mut db, account) = setup();
    let entries = || {
        vec![
            Transaction { purpose: "same".into(), ..pending("Coffee", -420, day(19)) },
            Transaction { purpose: "same".into(), ..booked("Coffee", -420, day(19), None) },
        ]
    };
    assert_eq!(db.apply_sync_batch(batch(account, entries())).unwrap().new_transactions, 2);

    let summary = db.apply_sync_batch(batch(account, entries())).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates, summary.updated_pending), (0, 1, 1));
    let coffees = find(&db, "Coffee");
    assert_eq!(coffees.len(), 2);
    assert_eq!(coffees.iter().filter(|tx| tx.status.is_booked()).count(), 1);
}

#[test]
fn a_statement_import_replaces_the_pending_entry_it_books() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(
        account,
        vec![Transaction { provenance: ref_provenance("ASR-1"), ..pending("Shop", -1_000, day(19)) }],
    ))
    .unwrap();
    let id = find(&db, "Shop")[0].id;
    db.transaction_mut(id).unwrap().category_id = Some(4);
    let statement = ParsedStatement {
        transactions: vec![Transaction {
            provenance: TransactionProvenance {
                source: TransactionSource::FileImport(crate::ImportFormat::Camt),
                ..ref_provenance("ASR-1")
            },
            ..booked("Shop", -1_000, day(20), None)
        }],
        ..ParsedStatement::default()
    };

    let summary = db.import_transactions(&statement, account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.replaced_pending), (0, 1));
    let shop = find(&db, "Shop");
    assert_eq!(shop.len(), 1);
    assert!(shop[0].status.is_booked());
    assert_eq!(shop[0].category_id, Some(4));
}

#[test]
fn the_oldest_synced_pending_entry_is_reported() {
    let (mut db, account) = setup();
    assert_eq!(db.oldest_synced_pending(account), None);
    db.add_transaction(account, Transaction { status: BookingStatus::Pending, ..booked("Manual", -1, day(1), None) })
        .unwrap();
    db.apply_sync_batch(batch(account, vec![pending("A", -1, day(14)), pending("B", -1, day(12))])).unwrap();
    assert_eq!(db.oldest_synced_pending(account), Some(day(12)));
}

// -- Balances and sync progress ----------------------------------------------------

#[test]
fn the_banks_balances_become_the_accounts() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![])).unwrap();
    let stored = db.account(account).unwrap();
    assert_eq!(stored.balance, eur(50_000));
    assert_eq!(stored.balance_date, Some(day(20)));
    assert_eq!(stored.available_balance, Some(eur(45_000)));
}

fn said(set: impl FnOnce(&mut crate::extras::ExtrasBuilder)) -> BankExtras {
    let mut extras = BankExtras::builder();
    set(&mut extras);
    extras.build()
}

/// The app's note on the account (which bookings an earlier version read)
/// is no word of the bank's.
#[test]
fn what_the_bank_says_with_a_balance_replaces_what_it_said_before() {
    use crate::extras::keys;
    let (mut db, account) = setup();
    db.account_mut(account).unwrap().extras = said(|extras| {
        _ = extras.put(keys::READ_EARLIER_THROUGH, 7).text(keys::PRODUCT_NAME, "Giro").put(keys::DUE_DATE, day(1))
    });
    let balance_details = said(|extras| _ = extras.text(keys::PRODUCT_NAME, "Giro Plus"));

    db.apply_sync_batch(SyncBatch { balance_details, ..batch(account, Vec::new()) }).unwrap();

    let expected = said(|extras| _ = extras.put(keys::READ_EARLIER_THROUGH, 7).text(keys::PRODUCT_NAME, "Giro Plus"));
    assert_eq!(db.account(account).unwrap().extras, expected);
}

#[test]
fn what_comes_with_a_balance_that_isnt_taken_isnt_either() {
    use crate::extras::keys;
    let older = SyncBalance { amount: eur(1), date: Some(day(1)) };
    let other_currency = SyncBalance { amount: usd(1), date: Some(day(20)) };
    for booked_balance in [None, Some(older), Some(other_currency)] {
        let (mut db, account) = setup();
        let before = said(|extras| _ = extras.text(keys::PRODUCT_NAME, "Giro"));
        let stored = db.account_mut(account).unwrap();
        (stored.extras, stored.balance_date) = (before.clone(), Some(day(19)));
        let balance_details = said(|extras| _ = extras.text(keys::PRODUCT_NAME, "Old"));
        db.apply_sync_batch(SyncBatch { booked_balance, balance_details, ..batch(account, Vec::new()) }).unwrap();
        assert_eq!(db.account(account).unwrap().extras, before, "{booked_balance:?}");
    }
}

/// Syncs overlap: the same statement again is the same record.
#[test]
fn overlapping_syncs_keep_one_record_per_statement() {
    use crate::extras::keys;
    let (mut db, account) = setup();
    let statement = |date, id: &str| BankStatement {
        day: Some(date),
        extras: said(|extras| _ = extras.text(keys::STATEMENT_ID, id)),
    };
    for (read, days) in [("A", [18, 19]), ("B", [19, 20])] {
        let statements = days.map(|d| statement(day(d), read)).into();
        db.apply_sync_batch(SyncBatch { statements, ..batch(account, Vec::new()) }).unwrap();
    }
    let kept: Vec<_> = db.statement_records.iter().map(|r| (r.day, r.extras.text(keys::STATEMENT_ID))).collect();
    assert_eq!(kept, [(day(18), Some("A")), (day(19), Some("B")), (day(20), Some("B"))]);
}

#[test]
fn a_balance_without_date_is_dated_on_the_fetch_day() {
    let (mut db, account) = setup();
    let mut input = batch(account, vec![]);
    input.booked_balance = Some(SyncBalance { amount: eur(7), date: None });
    input.available_balance = None;
    db.apply_sync_batch(input).unwrap();
    let stored = db.account(account).unwrap();
    assert_eq!((stored.balance, stored.balance_date, stored.available_balance), (eur(7), Some(day(20)), None));
}

#[test]
fn balances_in_another_currency_are_never_taken() {
    let (mut db, account) = setup();
    let mut input = batch(account, vec![]);
    input.booked_balance = Some(SyncBalance { amount: usd(7), date: None });
    input.available_balance = Some(SyncBalance { amount: usd(7), date: None });

    assert_eq!(db.apply_sync_batch(input).unwrap().balance, BalanceUpdate::CurrencyMismatch);
    let stored = db.account(account).unwrap();
    assert_eq!((stored.balance, stored.available_balance), (eur(100), None));
}

#[test]
fn an_older_balance_does_not_replace_a_newer_one() {
    let (mut db, account) = setup();
    db.account_mut(account).unwrap().balance_date = Some(day(19));
    let mut input = batch(account, vec![]);
    input.booked_balance = Some(SyncBalance { amount: eur(50_000), date: Some(day(18)) });
    assert_eq!(db.apply_sync_batch(input).unwrap().balance, BalanceUpdate::Outdated);
    assert_eq!(db.account(account).unwrap().balance, eur(100));
}

#[test]
fn a_balance_date_after_the_fetch_day_is_not_believed() {
    let (mut db, account) = setup();
    let mut input = batch(account, vec![]);
    input.booked_balance = Some(SyncBalance { amount: eur(50_000), date: Some(Date::MAX) });

    assert_eq!(db.apply_sync_batch(input).unwrap().balance, BalanceUpdate::Updated);
    assert_eq!(db.account(account).unwrap().balance_date, Some(day(20)), "as of the fetch");
}

#[test]
fn a_stored_balance_date_in_the_future_does_not_freeze_the_balance() {
    let (mut db, account) = setup();
    db.account_mut(account).unwrap().balance_date = Some(Date::MAX);

    assert_eq!(db.apply_sync_batch(batch(account, vec![])).unwrap().balance, BalanceUpdate::Updated);
    let stored = db.account(account).unwrap();
    assert_eq!((stored.balance, stored.balance_date), (eur(50_000), Some(day(20))));
}

#[test]
fn without_a_booked_balance_only_the_available_one_is_updated() {
    let (mut db, account) = setup();
    let mut input = batch(account, vec![]);
    input.booked_balance = None;
    assert_eq!(db.apply_sync_batch(input).unwrap().balance, BalanceUpdate::NotReported);
    let stored = db.account(account).unwrap();
    assert_eq!((stored.balance, stored.available_balance), (eur(100), Some(eur(45_000))));
}

#[test]
fn a_sync_records_its_progress_on_the_link_and_the_connection() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![])).unwrap();
    let link = db.account_link(account).unwrap();
    assert_eq!((link.last_sync, link.synced_through), (Some(Timestamp(1_000)), Some(day(20))));
    assert_eq!(db.bank_connection(CONNECTION).unwrap().last_sync, Some(Timestamp(1_000)));

    // Fetching older transactions later never moves the progress back.
    let mut older = batch(account, vec![]);
    older.fetched_at = Timestamp(2_000);
    older.transactions = Some(SyncedTransactions {
        from: day(1),
        to: day(5),
        entries: vec![],
        complete: true,
        pending: PendingReport::WithBooked,
        pending_list_failure: None,
        unreadable: false,
    });
    db.apply_sync_batch(older).unwrap();
    let link = db.account_link(account).unwrap();
    assert_eq!((link.last_sync, link.synced_through), (Some(Timestamp(2_000)), Some(day(20))));
}

#[test]
fn a_balance_only_batch_leaves_transactions_and_coverage_alone() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();
    let mut balances = batch(account, vec![]);
    balances.transactions = None;
    balances.fetched_at = Timestamp(5_000);

    let summary = db.apply_sync_batch(balances).unwrap();

    assert_eq!(summary.removed_pending, 0);
    assert_eq!(find(&db, "Cafe").len(), 1);
    let link = db.account_link(account).unwrap();
    assert_eq!((link.last_sync, link.synced_through), (Some(Timestamp(5_000)), Some(day(20))));
}

// -- Refusals ----------------------------------------------------------------------

#[test]
fn batches_for_vanished_or_unlinked_accounts_change_nothing() {
    let (mut db, account) = setup();
    let unlinked = db.add_account("Bank", "Cash".into(), AccountType::Cash, eur(0));
    let before = db.clone();

    assert_eq!(db.apply_sync_batch(batch(99, vec![])), Err(SyncError::UnknownAccount(99)));
    assert_eq!(
        db.apply_sync_batch(batch(unlinked, vec![pending("A", -1, day(15))])),
        Err(SyncError::NotLinked { account_id: unlinked, connection_id: CONNECTION })
    );
    let other_connection = SyncBatch { connection_id: 2, ..batch(account, vec![]) };
    assert_eq!(
        db.apply_sync_batch(other_connection),
        Err(SyncError::NotLinked { account_id: account, connection_id: 2 })
    );
    let mut backwards = batch(account, vec![]);
    backwards.transactions = Some(SyncedTransactions {
        from: day(20),
        to: day(10),
        entries: vec![],
        complete: true,
        pending: PendingReport::WithBooked,
        pending_list_failure: None,
        unreadable: false,
    });
    assert_eq!(db.apply_sync_batch(backwards), Err(SyncError::InvalidRange));
    assert_eq!(db, before);
}

#[test]
fn syncs_of_two_accounts_stay_apart() {
    let (mut db, giro) = setup();
    let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    let remote = BankAccount { backend_ref: Some("2".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(CONNECTION, &[(remote, LinkDecision::Link(savings))]).unwrap();
    db.apply_sync_batch(batch(giro, vec![pending("Cafe", -420, day(19)), booked("Shop", -1, day(12), None)])).unwrap();

    let summary = db.apply_sync_batch(batch(savings, vec![booked("Shop", -1, day(12), None)])).unwrap();

    assert_eq!(summary.new_transactions, 1, "the same booking on another account is another booking");
    assert_eq!(find(&db, "Cafe").len(), 1, "the other account's pending entries stay");
}

fn file_statement(entries: Vec<Transaction>) -> ParsedStatement {
    let transactions = entries
        .into_iter()
        .map(|tx| Transaction {
            provenance: TransactionProvenance {
                source: TransactionSource::FileImport(crate::ImportFormat::Camt),
                ..tx.provenance
            },
            ..tx
        })
        .collect();
    ParsedStatement { transactions, ..ParsedStatement::default() }
}

fn with_text(tx: Transaction, purpose: &str, e2e: Option<&str>) -> Transaction {
    Transaction { purpose: purpose.into(), end_to_end_reference: e2e.map(Into::into), ..tx }
}

#[test]
fn a_booking_from_a_file_and_from_the_bank_with_other_refs_and_wrapping_is_stored_once() {
    let (mut db, account) = setup();
    let from_file = with_text(booked("Stadtwerke", -4_250, day(12), Some("ASR-1")), "Abschlag Mai Vertrag 4711", None);
    db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));
    let from_bank =
        with_text(booked("STADTWERKE MUSTERST", -4_250, day(12), Some("BREF-9")), "Abschlag Mai Vertrag 47\n11", None);

    let summary = db.apply_sync_batch(batch(account, vec![from_bank])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    assert_eq!(of_account(&db, account).len(), 1);
}

#[test]
fn an_end_to_end_reference_recognises_a_booking_across_sources() {
    let (mut db, account) = setup();
    let synced = with_text(booked("Shop", -1_999, day(12), Some("BREF-1")), "Order", Some("E2E-77"));
    db.apply_sync_batch(batch(account, vec![synced])).unwrap();
    let from_file =
        with_text(booked("Shop GmbH", -1_999, day(12), Some("ASR-1")), "Order 123 Shop GmbH", Some("E2E-77"));

    let summary = db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.skipped_duplicates), (0, 1));
}

/// Regression: an incoming booking that merely reused a stored booking's
/// reference used to block that booking from being recognised across
/// sources, so its copy from the other source was stored a second time.
#[test]
fn a_reused_reference_does_not_keep_a_booking_from_being_recognised_across_sources() {
    let (mut db, account) = setup();
    let from_file = with_text(booked("Shop GmbH", -1_999, day(12), Some("7")), "Order 123 Shop GmbH", Some("E2E-77"));
    db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));
    let other = booked("Kiosk", -250, day(14), Some("7"));
    let synced = with_text(booked("Shop", -1_999, day(12), Some("BREF-1")), "Order", Some("E2E-77"));

    let summary = db.apply_sync_batch(batch(account, vec![other, synced])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (1, 1));
    assert_eq!((find(&db, "Shop GmbH").len(), find(&db, "Shop").len(), find(&db, "Kiosk").len()), (1, 0, 1));
}

#[test]
fn cross_source_matching_never_merges_when_in_doubt() {
    let (mut db, account) = setup();
    let coffee = |r: &str| with_text(booked("Cafe", -420, day(12), Some(r)), "Kartenzahlung Cafe am Markt", None);
    db.import_transactions(
        &file_statement(vec![coffee("ASR-1"), coffee("ASR-2")]),
        account,
        IMPORT_DAY,
        crate::Timestamp(0),
    );

    // Two stored candidates for one key: not unique.
    let summary = db.apply_sync_batch(batch(account, vec![coffee("BREF-1")])).unwrap();
    assert_eq!(summary.new_transactions, 1);

    // The same source with another reference is another booking.
    let (mut db, account) = setup();
    let rent = |r: &str| with_text(booked("Landlord", -90_000, day(1), Some(r)), "Miete Mai Wohnung 3 links", None);
    db.apply_sync_batch(batch(account, vec![rent("BREF-1")])).unwrap();
    let summary = db.apply_sync_batch(batch(account, vec![rent("BREF-1"), rent("BREF-2")])).unwrap();
    assert_eq!((summary.duplicates, summary.new_transactions), (1, 1));

    // Short texts and other amounts or days don't match.
    let (mut db, account) = setup();
    let short = |r: &str, minor, d| with_text(booked("X", minor, day(d), Some(r)), "Miete", None);
    db.import_transactions(&file_statement(vec![short("ASR-1", -100, 5)]), account, IMPORT_DAY, crate::Timestamp(0));
    let summary = db.apply_sync_batch(batch(account, vec![short("BREF-1", -100, 5)])).unwrap();
    assert_eq!(summary.new_transactions, 1);
    let long = |r: &str, minor, d| with_text(booked("X", minor, day(d), Some(r)), "Rechnung 2026-0042 vom Mai", None);
    db.import_transactions(&file_statement(vec![long("ASR-2", -100, 5)]), account, IMPORT_DAY, crate::Timestamp(0));
    let summary = db.apply_sync_batch(batch(account, vec![long("BREF-2", -101, 5), long("BREF-3", -100, 6)])).unwrap();
    assert_eq!(summary.new_transactions, 2);
}

#[test]
fn the_counterparty_iban_recognises_the_only_booking_of_its_day_and_amount() {
    let (mut db, account) = setup();
    let with_iban = |tx: Transaction, purpose: &str| Transaction {
        counterparty_iban: Some("DE02 1203 0000 0000 2020 51".into()),
        ..with_text(tx, purpose, None)
    };
    let from_file = with_iban(booked("Verein", -2_400, day(12), Some("ASR-1")), "Beitrag");
    db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));
    let from_bank = with_iban(booked("VEREIN E.V.", -2_400, day(12), Some("BREF-1")), "Mitgliedsbeitrag 2026");

    let summary = db.apply_sync_batch(batch(account, vec![from_bank])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
}

#[test]
fn a_direct_debit_mandate_recognises_the_only_booking_of_its_day_and_amount() {
    let (mut db, account) = setup();
    let debit = |tx: Transaction| Transaction {
        creditor_id: Some("DE98ZZZ09999999999".into()),
        mandate_reference: Some("M-17".into()),
        ..tx
    };
    db.apply_sync_batch(batch(account, vec![debit(booked("Telco", -3_999, day(3), Some("BREF-1")))])).unwrap();

    let from_file = debit(with_text(booked("Telco GmbH", -3_999, day(3), Some("ASR-1")), "Rechnung 05/2026", None));
    let summary = db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.skipped_duplicates), (0, 1));
}

#[test]
fn counterparty_keys_never_merge_when_another_booking_has_the_same_day_and_amount() {
    // Purposes differ between the sources, so only the IBAN could match.
    let iban = |tx: Transaction| Transaction {
        counterparty_iban: Some("DE02120300000000202051".into()),
        purpose: format!("{} {}", tx.counterparty, tx.provenance.bank_ref.as_deref().unwrap_or_default()),
        ..tx
    };

    // Two bookings of that day and amount in the file (only one with the IBAN).
    let (mut db, account) = setup();
    let first = iban(booked("Kiosk", -500, day(7), Some("ASR-1")));
    let second = with_text(booked("Bakery", -500, day(7), Some("ASR-2")), "Kartenzahlung", None);
    db.import_transactions(&file_statement(vec![first, second]), account, IMPORT_DAY, crate::Timestamp(0));
    let summary = db.apply_sync_batch(batch(account, vec![iban(booked("KIOSK", -500, day(7), Some("B-1")))])).unwrap();
    assert_eq!(summary.new_transactions, 1, "ambiguous on the stored side");

    // Two of that day and amount in the batch.
    let (mut db, account) = setup();
    db.import_transactions(
        &file_statement(vec![iban(booked("Kiosk", -500, day(7), Some("ASR-1")))]),
        account,
        IMPORT_DAY,
        crate::Timestamp(0),
    );
    let other = with_text(booked("Bakery", -500, day(7), Some("B-2")), "Kartenzahlung", None);
    let summary =
        db.apply_sync_batch(batch(account, vec![iban(booked("KIOSK", -500, day(7), Some("B-1"))), other])).unwrap();
    assert_eq!(summary.new_transactions, 2, "ambiguous in the batch");
}

#[test]
fn a_transaction_moved_to_another_account_is_still_recognised_on_its_own() {
    let (mut db, account) = setup();
    let other = db.add_account("Bank", "Household".into(), AccountType::Checking, eur(0));
    let rent = with_text(booked("Landlord", -90_000, day(1), Some("BREF-1")), "Miete Mai Wohnung 3 links", None);
    db.apply_sync_batch(batch(account, vec![rent.clone()])).unwrap();
    let id = of_account(&db, account)[0].id;
    db.transactions.by_id_mut(id).unwrap().account_id = other;

    let summary = db.apply_sync_batch(batch(account, vec![rent])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    assert!(of_account(&db, account).is_empty(), "not brought back");
}

#[test]
fn a_transaction_moved_in_from_another_account_does_not_hide_this_accounts_bookings() {
    let (mut db, account) = setup();
    let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
    let remote = BankAccount { backend_ref: Some("2".into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(CONNECTION, &[(remote, LinkDecision::Link(savings))]).unwrap();
    let booking = booked("Shop", -1_000, day(12), Some("BREF-1"));
    db.apply_sync_batch(batch(account, vec![booking.clone()])).unwrap();
    let id = of_account(&db, account)[0].id;
    db.transactions.by_id_mut(id).unwrap().account_id = savings;

    // The savings account's own booking with the same reference.
    let summary = db.apply_sync_batch(batch(savings, vec![booking])).unwrap();

    assert_eq!((summary.new_transactions, summary.possible_duplicates), (1, 1), "there, and marked");
}

#[test]
fn pending_entries_from_a_file_are_provisional() {
    let (mut db, account) = setup();
    let noted =
        Transaction { purpose: "Kartenzahlung Baumarkt Filiale 12".into(), ..pending("Baumarkt", -2_500, day(14)) };
    let interim = file_statement(vec![noted.clone()]);
    assert_eq!(db.import_transactions(&interim, account, IMPORT_DAY, crate::Timestamp(0)).imported, 1);
    assert_eq!(
        db.import_transactions(&interim, account, IMPORT_DAY, crate::Timestamp(0)).skipped_duplicates,
        1,
        "re-import is harmless"
    );

    let booking = Transaction { status: BookingStatus::Booked, ..noted };
    let summary = db.apply_sync_batch(batch(account, vec![booking])).unwrap();

    assert_eq!(summary.updated_pending, 1);
    let stored = of_account(&db, account);
    assert_eq!(stored.len(), 1);
    assert!(stored[0].status.is_booked());
}

// -- Deleted bookings ------------------------------------------------------------

#[test]
fn a_deleted_booking_does_not_come_back_with_an_overlapping_sync() {
    let (mut db, account) = setup();
    let entries = vec![booked("Shop", -1_000, day(12), Some("R1")), booked("Rent", -80_000, day(11), None)];
    db.apply_sync_batch(batch(account, entries.clone())).unwrap();
    for counterparty in ["Shop", "Rent"] {
        let id = find(&db, counterparty)[0].id;
        assert!(db.remove_transaction(id).unwrap());
    }

    let summary = db.apply_sync_batch(batch(account, entries.clone())).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 2));
    assert!(of_account(&db, account).is_empty());
    // A file with the same bookings doesn't bring them back either.
    let file = file_statement(entries);
    assert_eq!(db.import_transactions(&file, account, IMPORT_DAY, crate::Timestamp(0)).imported, 0);
}

#[test]
fn deleting_bookings_at_once_remembers_each_like_deleting_them_one_by_one() {
    let (mut db, account) = setup();
    let entries = vec![
        booked("Shop", -1_000, day(12), Some("R1")),
        booked("Rent", -80_000, day(11), None),
        booked("Cafe", -420, day(10), None),
    ];
    db.apply_sync_batch(batch(account, entries.clone())).unwrap();
    let ids: HashSet<u64> = ["Shop", "Rent"].iter().map(|counterparty| find(&db, counterparty)[0].id).collect();
    let mut one_by_one = db.clone();
    for tx in db.transactions.iter().filter(|tx| ids.contains(&tx.id)) {
        one_by_one.remove_transaction(tx.id).unwrap();
    }

    assert_eq!(db.remove_transactions(&ids), Ok(2));

    assert_eq!(db, one_by_one);
    assert_eq!(db.apply_sync_batch(batch(account, entries)).unwrap().new_transactions, 0);
    assert_eq!(of_account(&db, account).len(), 1);
}

#[test]
fn deleting_one_of_two_identical_bookings_keeps_the_other_and_a_third_is_new() {
    let (mut db, account) = setup();
    let coffee = || booked("Coffee", -420, day(12), None);
    db.apply_sync_batch(batch(account, vec![coffee(), coffee()])).unwrap();
    let second = find(&db, "Coffee").iter().find(|tx| tx.provenance.fingerprint.unwrap().occurrence == 1).unwrap().id;
    db.remove_transaction(second).unwrap();

    db.apply_sync_batch(batch(account, vec![coffee(), coffee()])).unwrap();
    assert_eq!(find(&db, "Coffee").len(), 1, "the deleted occurrence stays deleted, the other stays");

    let summary = db.apply_sync_batch(batch(account, vec![coffee(), coffee(), coffee()])).unwrap();
    assert_eq!(summary.new_transactions, 1, "a genuinely new identical booking is not hidden");
    assert_eq!(find(&db, "Coffee").len(), 2);
}

#[test]
fn a_deleted_booking_with_a_reused_reference_does_not_hide_another_booking() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![booked("Shop", -1_000, day(12), Some("7"))])).unwrap();
    db.remove_transaction(find(&db, "Shop")[0].id).unwrap();

    let summary = db.apply_sync_batch(batch(account, vec![booked("Kiosk", -250, day(14), Some("7"))])).unwrap();

    assert_eq!(summary.new_transactions, 1);
}

#[test]
fn a_deleted_pending_entry_does_not_hide_its_booking() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();
    db.remove_transaction(find(&db, "Cafe")[0].id).unwrap();

    let still_pending = db.apply_sync_batch(batch(account, vec![pending("Cafe", -420, day(19))])).unwrap();
    assert_eq!(still_pending.new_transactions, 0, "the deleted pending entry stays deleted");

    let booked_now = Transaction { purpose: "pending".into(), ..booked("Cafe", -420, day(19), None) };
    let summary = db.apply_sync_batch(batch(account, vec![booked_now])).unwrap();
    assert_eq!(summary.new_transactions, 1);
    assert!(find(&db, "Cafe")[0].status.is_booked());
}

#[test]
fn a_deleted_bank_booking_does_not_come_back_from_a_statement_file() {
    let (mut db, account) = setup();
    let from_bank =
        with_text(booked("STADTWERKE MUSTERST", -4_250, day(12), Some("BREF-9")), "Abschlag Mai Vertrag 47\n11", None);
    db.apply_sync_batch(batch(account, vec![from_bank])).unwrap();
    db.remove_transaction(find(&db, "STADTWERKE MUSTERST")[0].id).unwrap();

    // The same booking in the file: other reference, other wrapping.
    let from_file = with_text(booked("Stadtwerke", -4_250, day(12), Some("ASR-1")), "Abschlag Mai Vertrag 4711", None);
    // A genuinely new booking of the same day and amount still comes in.
    let other = with_text(booked("Stadtwerke", -4_250, day(12), Some("ASR-2")), "Abschlag Juni Vertrag 4711", None);
    let summary =
        db.import_transactions(&file_statement(vec![from_file, other]), account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.skipped_duplicates), (1, 1));
    let stored = of_account(&db, account);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].purpose, "Abschlag Juni Vertrag 4711");
}

#[test]
fn a_deleted_file_booking_does_not_come_back_from_a_sync() {
    let (mut db, account) = setup();
    let from_file =
        with_text(booked("Shop GmbH", -1_999, day(12), Some("ASR-1")), "Order 123 Shop GmbH", Some("E2E-77"));
    db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));
    db.remove_transaction(find(&db, "Shop GmbH")[0].id).unwrap();

    let synced = with_text(booked("Shop", -1_999, day(12), Some("BREF-1")), "Order", Some("E2E-77"));
    let summary = db.apply_sync_batch(batch(account, vec![synced.clone()])).unwrap();

    assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    assert!(of_account(&db, account).is_empty());
    // And then, from the bank's side, it is a deleted booking like any
    // other: an overlapping sync doesn't bring it back either.
    assert_eq!(db.apply_sync_batch(batch(account, vec![synced])).unwrap().new_transactions, 0);
}

#[test]
fn a_deleted_booking_from_the_other_source_never_hides_a_booking_when_in_doubt() {
    let (mut db, account) = setup();
    let coffee = |r: &str| with_text(booked("Cafe", -420, day(12), Some(r)), "Kartenzahlung Cafe am Markt", None);
    db.apply_sync_batch(batch(account, vec![coffee("BREF-1")])).unwrap();
    db.remove_transaction(find(&db, "Cafe")[0].id).unwrap();

    // The file has two identical coffees: which one was deleted is unknown.
    let summary = db.import_transactions(
        &file_statement(vec![coffee("ASR-1"), coffee("ASR-2")]),
        account,
        IMPORT_DAY,
        crate::Timestamp(0),
    );

    assert_eq!(summary.imported, 2);
}

#[test]
fn deleted_manual_entries_leave_nothing_behind() {
    let (mut db, account) = setup();
    let id = db.add_transaction(account, booked("Manual", -100, day(12), None)).unwrap();
    db.remove_transaction(id).unwrap();
    assert!(db.dismissed_bookings.is_empty());
}

#[test]
fn deleted_bookings_are_remembered_only_up_to_a_bound_and_go_with_their_account() {
    let (mut db, account) = setup();
    let entries: Vec<Transaction> = (0..=MAX_DISMISSED_PER_ACCOUNT)
        .map(|i| booked("Shop", -1 - i as i64, day(1 + (i % 28) as u32), Some(&format!("R{i}"))))
        .collect();
    let mut input = batch(account, entries);
    input.transactions.as_mut().unwrap().from = day(1);
    db.apply_sync_batch(input).unwrap();
    let ids: Vec<u64> = of_account(&db, account).iter().map(|tx| tx.id).collect();
    for id in ids {
        db.remove_transaction(id).unwrap();
    }

    assert_eq!(db.dismissed_bookings.len(), MAX_DISMISSED_PER_ACCOUNT);
    // The one forgotten has the oldest booking date.
    let first_day = |entries: usize| (0..entries).filter(|i| i % 28 == 0).count();
    assert_eq!(
        db.dismissed_bookings.iter().filter(|d| d.booking_date == day(1)).count(),
        first_day(MAX_DISMISSED_PER_ACCOUNT + 1) - 1
    );
    assert!(db.remove_account(account));
    assert!(db.dismissed_bookings.is_empty());
}

// -- Balances and edits ------------------------------------------------------------

#[test]
fn editing_or_deleting_a_synced_or_pending_entry_leaves_the_bank_balance_alone() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(
        account,
        vec![booked("Shop", -1_000, day(12), Some("R1")), pending("Cafe", -420, day(19))],
    ))
    .unwrap();
    let balance = db.account(account).unwrap().balance;

    let shop = find(&db, "Shop")[0].clone();
    db.update_transaction(shop.id, account, Transaction { amount: eur(-2_000), ..shop.clone() }).unwrap();
    db.remove_transaction(shop.id).unwrap();
    db.remove_transaction(find(&db, "Cafe")[0].id).unwrap();

    assert_eq!(db.account(account).unwrap().balance, balance);
}

#[test]
fn only_booked_manual_entries_move_the_balance() {
    let (mut db, account) = setup();
    let pending_id = db
        .add_transaction(
            account,
            Transaction { status: BookingStatus::Pending, ..booked("Manual", -40, day(12), None) },
        )
        .unwrap();
    assert_eq!(db.account(account).unwrap().balance, eur(100), "pending entries aren't in the booked balance");

    let pending_entry = db.transaction(pending_id).unwrap().clone();
    db.update_transaction(pending_id, account, Transaction { status: BookingStatus::Booked, ..pending_entry }).unwrap();
    assert_eq!(db.account(account).unwrap().balance, eur(60), "booking it moves the balance");

    db.remove_transaction(pending_id).unwrap();
    assert_eq!(db.account(account).unwrap().balance, eur(100));
}

#[test]
fn a_pending_entry_from_an_earlier_window_is_replaced_by_its_booking() {
    let (mut db, account) = setup();
    // Imported from a file (no sync window covers it later).
    let from_file = Transaction { end_to_end_reference: Some("E2E-9".into()), ..pending("Shop", -1_000, day(3)) };
    db.import_transactions(&file_statement(vec![from_file]), account, IMPORT_DAY, crate::Timestamp(0));

    // The booking arrives with another date, text and reference, outside
    // the shift that would supersede by reference.
    let booking =
        Transaction { end_to_end_reference: Some("E2E-9".into()), ..booked("SHOP GMBH", -1_000, day(25), Some("B1")) };
    let summary = db.import_transactions(&file_statement(vec![booking]), account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.replaced_pending), (0, 1));
    assert_eq!(of_account(&db, account).len(), 1);
    assert!(of_account(&db, account)[0].status.is_booked());
}

#[test]
fn an_earlier_identical_purchase_in_a_file_does_not_replace_a_pending_entry() {
    let (mut db, account) = setup();
    db.apply_sync_batch(batch(account, vec![pending("Coffee", -420, day(19))])).unwrap();
    let id = find(&db, "Coffee")[0].id;
    db.transaction_mut(id).unwrap().category_id = Some(4);

    // A statement with last week's coffee: same amount and counterparty,
    // but booked before today's purchase was even made.
    let earlier = Transaction { purpose: "Coffee last week".into(), ..booked("Coffee", -420, day(12), None) };
    let summary = db.import_transactions(&file_statement(vec![earlier]), account, IMPORT_DAY, crate::Timestamp(0));

    assert_eq!((summary.imported, summary.replaced_pending), (1, 0));
    let pending_entry = db.transaction(id).expect("the pending entry stays");
    assert_eq!(pending_entry.category_id, Some(4));
    assert!(!pending_entry.status.is_booked());
}

mod batches;
mod completing;
mod earlier;
mod equal;
mod pending;
mod switch;
