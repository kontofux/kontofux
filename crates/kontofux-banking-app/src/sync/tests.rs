/* sync/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::{
    AccountServices, AccountType, Availability, BackendId, BalanceUpdate, BankAccount, ConnectionKind, Currency,
    FinTsPinTan, LinkDecision, Money, TransactionSource,
};

use super::*;
use kontofux_banking::types::AccountData;
use kontofux_core::BookingStatus;

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

const TODAY: Date = Date::new(2026, 5, 20).unwrap();

fn options() -> SyncOptions {
    SyncOptions { today: TODAY, history_from: None }
}

fn everything() -> SupportedOperations {
    SupportedOperations { balances: true, transactions: true, ..SupportedOperations::default() }
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn fints(bank_code: &str) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: bank_code.into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

/// Two connections: the first with accounts "Giro" (ref 11) and "Savings"
/// (ref 12), the second with "Card" (ref 21); plus an unlinked "Cash".
struct Fixture {
    db: Database,
    first: u64,
    second: u64,
    giro: u64,
    savings: u64,
    card: u64,
    cash: u64,
}

fn fixture() -> Fixture {
    let mut db = Database::default();
    let backend = BackendId::new("fake").unwrap();
    let first = db.add_bank_connection("First".into(), fints("12030000"), backend.clone(), Some("1".into()));
    let second = db.add_bank_connection("Second".into(), fints("10020030"), backend, Some("2".into()));
    let mut add = |name: &str| db.add_account("Bank", name.into(), AccountType::Checking, eur(0));
    let (giro, savings, card, cash) = (add("Giro"), add("Savings"), add("Card"), add("Cash"));
    let remote = |backend_ref: &str, iban: &str| BankAccount {
        backend_ref: Some(backend_ref.into()),
        iban: Some(iban.into()),
        currency: Some(Currency::EUR),
        ..BankAccount::default()
    };
    db.link_bank_accounts(
        first,
        &[
            (remote("11", "DE02120300000000202051"), LinkDecision::Link(giro)),
            (remote("12", "DE02120300000000202052"), LinkDecision::Link(savings)),
        ],
    )
    .unwrap();
    db.link_bank_accounts(second, &[(remote("21", "DE02100200300000000021"), LinkDecision::Link(card))]).unwrap();
    Fixture { db, first, second, giro, savings, card, cash }
}

fn planned_ids(plans: &[ConnectionPlan]) -> Vec<(u64, Vec<u64>)> {
    plans.iter().map(|plan| (plan.connection_id, plan.accounts.iter().map(|a| a.account_id).collect())).collect()
}

// -- Planning ------------------------------------------------------------------

#[test]
fn scopes_select_connections_and_accounts() {
    let f = fixture();
    let ids = |scope| planned_ids(&plan(&f.db, scope, options(), everything()));

    assert_eq!(ids(SyncScope::All), [(f.first, vec![f.giro, f.savings]), (f.second, vec![f.card])]);
    assert_eq!(ids(SyncScope::Connection(f.second)), [(f.second, vec![f.card])]);
    assert_eq!(ids(SyncScope::Account(f.savings)), [(f.first, vec![f.savings])]);
    assert!(ids(SyncScope::Account(f.cash)).is_empty(), "unlinked accounts are not synced");
    assert!(ids(SyncScope::Connection(99)).is_empty());
}

#[test]
fn connections_without_linked_accounts_are_skipped() {
    let mut f = fixture();
    f.db.remove_account(f.card);
    assert_eq!(
        planned_ids(&plan(&f.db, SyncScope::All, options(), everything())),
        [(f.first, vec![f.giro, f.savings])]
    );
}

#[test]
fn the_request_identifies_login_and_accounts() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let Request::FetchAccountData { connection, fetch } = plans[0].request() else {
        panic!("not a fetch request");
    };
    assert_eq!(connection.backend_ref.as_deref(), Some("1"));
    assert_eq!(fetch.accounts.len(), 2);
    let giro = &fetch.accounts[0];
    assert_eq!(giro.account.backend_ref.as_deref(), Some("11"));
    assert_eq!(giro.account.iban.as_deref(), Some("DE02120300000000202051"));
    assert_eq!(giro.account.bank_code.as_deref(), Some("12030000"));
    assert!(giro.balances);
    assert_eq!(giro.transactions, Some(DateRange { from: day(2, 20), to: Some(TODAY) }));
    use kontofux_banking::Validate;
    assert!(plans[0].request().validate().is_ok());
}

fn services(balance: Availability, transactions: Availability) -> AccountServices {
    AccountServices {
        balance,
        transactions,
        statements: Availability::NotOffered,
        transfers: Availability::NotOffered,
        instant_transfers: Availability::NotOffered,
        scheduled_transfers: Availability::NotOffered,
        standing_orders: Availability::NotOffered,
        standing_order_changes: Availability::NotOffered,
        standing_order_change_rules: None,
        payee_verification: Availability::NotOffered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings: Availability::NotOffered,
        holdings_tan_required: false,
        depot_movements: Availability::NotOffered,
    }
}

#[test]
fn only_what_the_bank_offers_an_account_is_requested() {
    let mut f = fixture();
    let set = |db: &mut Database, connection, backend_ref: &str, offered| {
        let account = BankAccount { backend_ref: Some(backend_ref.into()), ..BankAccount::default() };
        assert!(db.set_link_services(connection, &account, offered));
    };
    set(&mut f.db, f.first, "11", services(Availability::Offered, Availability::NotOffered));
    set(&mut f.db, f.first, "12", services(Availability::NotOffered, Availability::NotOffered));
    set(&mut f.db, f.second, "21", services(Availability::BankDecides, Availability::BankDecides));

    let plans = plan(&f.db, SyncScope::All, options(), everything());

    assert_eq!(planned_ids(&plans), [(f.first, vec![f.giro]), (f.second, vec![f.card])], "nothing for the savings");
    let giro = &plans[0].accounts[0].fetch;
    assert!(giro.balances && giro.transactions.is_none());
    let card = &plans[1].accounts[0].fetch;
    assert!(card.balances && card.transactions.is_some(), "where the bank decides, Kontofux tries");
}

#[test]
fn only_supported_data_is_requested() {
    let f = fixture();
    let balances_only = SupportedOperations { balances: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::All, options(), balances_only);
    assert!(plans.iter().flat_map(|p| &p.accounts).all(|a| a.fetch.balances && a.fetch.transactions.is_none()));

    let transactions_only = SupportedOperations { transactions: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::All, options(), transactions_only);
    assert!(plans.iter().flat_map(|p| &p.accounts).all(|a| !a.fetch.balances && a.fetch.transactions.is_some()));

    assert!(plan(&f.db, SyncScope::All, options(), SupportedOperations::default()).is_empty());
}

fn link(synced_through: Option<Date>) -> AccountLink {
    AccountLink {
        account_id: 1,
        connection_id: 1,
        backend_ref: None,
        iban: None,
        account_number: None,
        sub_account_id: None,
        last_sync: None,
        synced_through,
        services: None,
        depot_synced_through: None,
    }
}

#[test]
fn the_first_sync_covers_the_last_ninety_days() {
    let range = transaction_range(&link(None), None, options());
    assert_eq!(range, DateRange { from: day(2, 20), to: Some(TODAY) });
    assert_eq!(range.from.days_until(TODAY) + 1, FIRST_SYNC_DAYS);
}

#[test]
fn later_syncs_overlap_the_last_one() {
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, options()).from, day(5, 5));
    // A long pause is caught up completely.
    assert_eq!(transaction_range(&link(Some(day(1, 15))), None, options()).from, day(1, 5));
}

#[test]
fn the_range_reaches_back_to_stored_pending_entries_but_not_beyond_the_first_sync_range() {
    let synced = link(Some(day(5, 15)));
    assert_eq!(transaction_range(&synced, Some(day(4, 30)), options()).from, day(4, 30));
    assert_eq!(transaction_range(&synced, Some(day(5, 12)), options()).from, day(5, 5));
    assert_eq!(transaction_range(&synced, Some(day(1, 2)), options()).from, day(5, 5));
}

#[test]
fn older_history_can_be_requested() {
    let older = SyncOptions { history_from: Some(day(1, 1)), ..options() };
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, older).from, day(1, 1));
    let newer = SyncOptions { history_from: Some(day(5, 18)), ..options() };
    assert_eq!(transaction_range(&link(Some(day(5, 15))), None, newer).from, day(5, 5));
}

#[test]
fn a_clock_set_back_still_yields_a_valid_range() {
    let range = transaction_range(&link(Some(day(12, 31))), None, options());
    assert_eq!(range, DateRange { from: TODAY, to: Some(TODAY) });
}

// -- Results -------------------------------------------------------------------

fn remote(counterparty: &str, minor: i64, status: BookingStatus) -> RemoteTransaction {
    RemoteTransaction {
        booking_date: day(5, 18),
        value_date: Some(day(5, 19)),
        amount: eur(minor),
        status,
        counterparty_name: Some(counterparty.into()),
        counterparty_iban: Some("DE02120300000000202099".into()),
        counterparty_bic: Some("BYLADEM1001".into()),
        purpose: "Invoice 42".into(),
        end_to_end_reference: Some("E2E-1".into()),
        customer_reference: Some("KREF-1".into()),
        mandate_reference: Some("MREF-1".into()),
        creditor_id: Some("DE98ZZZ09999999999".into()),
        purpose_code: Some("GDDS".into()),
        transaction_code: Some("105".into()),
        booking_key: Some("NDDT".into()),
        booking_text: Some("SEPA-LASTSCHRIFT".into()),
        text_key_extension: Some("000".into()),
        primanota_number: Some("9310".into()),
        batch_reference: None,
        return_reason: None,
        bank_ref: Some("BANKREF-1".into()),
        external_id: Some("FI-1".into()),
    }
}

fn data(transactions: Vec<RemoteTransaction>) -> AccountData {
    AccountData {
        booked_balance: Some(Balance { amount: eur(12_345), date: Some(day(5, 19)) }),
        available_balance: Some(Balance { amount: eur(10_000), date: None }),
        transactions: Some(transactions),
        read_range: None,
        incomplete: false,
        skipped_entries: 0,
    }
}

/// The result for `planned`: with transactions, of the range asked for
/// unless `outcome` names one (as a backend reports the range it read).
fn result_for(planned: &PlannedAccount, mut outcome: Result<AccountData, BankError>) -> AccountFetchResult {
    if let Ok(data) = &mut outcome {
        if data.transactions.is_some() && data.read_range.is_none() {
            data.read_range = planned.fetch.transactions;
        }
    }
    AccountFetchResult { account: planned.fetch.account.clone(), outcome }
}

#[test]
fn bank_bookings_become_transactions_field_by_field() {
    let tx = to_transaction(remote("Stadtwerke", -4_200, BookingStatus::Booked));
    assert_eq!(tx.counterparty, "Stadtwerke");
    assert_eq!(tx.purpose, "Invoice 42");
    assert_eq!(tx.amount, eur(-4_200));
    assert_eq!((tx.booking_date, tx.value_date, tx.status.is_booked()), (day(5, 18), Some(day(5, 19)), true));
    assert_eq!(tx.counterparty_iban.as_deref(), Some("DE02120300000000202099"));
    assert_eq!(tx.counterparty_bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!(tx.end_to_end_reference.as_deref(), Some("E2E-1"));
    assert_eq!(tx.customer_reference.as_deref(), Some("KREF-1"));
    assert_eq!(tx.mandate_reference.as_deref(), Some("MREF-1"));
    assert_eq!(tx.creditor_id.as_deref(), Some("DE98ZZZ09999999999"));
    assert_eq!(tx.purpose_code.as_deref(), Some("GDDS"));
    assert_eq!(tx.transaction_code.as_deref(), Some("105"));
    assert_eq!(tx.booking_key.as_deref(), Some("NDDT"));
    assert_eq!(tx.booking_text.as_deref(), Some("SEPA-LASTSCHRIFT"));
    assert_eq!(tx.text_key_extension.as_deref(), Some("000"));
    assert_eq!(tx.primanota_number.as_deref(), Some("9310"));
    assert_eq!(tx.provenance.bank_ref.as_deref(), Some("BANKREF-1"));
    assert_eq!(tx.provenance.external_id.as_deref(), Some("FI-1"));
    assert_eq!((tx.category_id, tx.comment.as_deref(), tx.checkmark), (None, None, false));

    let anonymous =
        to_transaction(RemoteTransaction { counterparty_name: None, ..remote("x", -1, BookingStatus::Pending) });
    assert_eq!(anonymous.counterparty, "");
    assert!(!anonymous.status.is_booked());
}

#[test]
fn results_become_batches_and_errors_stay_per_account() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let failure = BankError::new(BankErrorKind::Rejected, "job rejected").with_bank_message("9010 Konto gesperrt");
    let results = vec![
        result_for(
            &plans[0].accounts[0],
            Ok(data(vec![remote("A", -1, BookingStatus::Booked), remote("B", -2, BookingStatus::Pending)])),
        ),
        result_for(&plans[0].accounts[1], Err(failure.clone())),
    ];

    let outcomes = batches(&plans[0], results, Timestamp(77), TODAY).unwrap();

    assert_eq!(outcomes.len(), 2);
    let batch = outcomes[0].result.as_ref().unwrap();
    assert_eq!((batch.connection_id, batch.account_id), (f.first, f.giro));
    assert_eq!((batch.fetched_at, batch.fetched_on), (Timestamp(77), TODAY));
    assert_eq!(batch.booked_balance, Some(SyncBalance { amount: eur(12_345), date: Some(day(5, 19)) }));
    assert_eq!(batch.available_balance, Some(SyncBalance { amount: eur(10_000), date: None }));
    let transactions = batch.transactions.as_ref().unwrap();
    assert_eq!((transactions.from, transactions.to), (day(2, 20), TODAY));
    assert_eq!(transactions.entries.len(), 2);
    assert_eq!(outcomes[1].account_id, f.savings);
    assert_eq!(outcomes[1].result, Err(failure));
}

#[test]
fn accounts_without_transaction_data_get_balances_only() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.card), options(), everything());
    let results = vec![result_for(
        &plans[0].accounts[0],
        Ok(AccountData { transactions: None, skipped_entries: 2, ..data(vec![]) }),
    )];

    let outcomes = batches(&plans[0], results, Timestamp(1), TODAY).unwrap();

    assert_eq!(outcomes[0].notes, SyncNotes { skipped_entries: 2, ..SyncNotes::default() });
    let batch = outcomes[0].result.as_ref().unwrap();
    assert!(batch.transactions.is_none() && batch.booked_balance.is_some());
}

#[test]
fn a_shortened_range_is_what_counts_as_synced_and_is_noted() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let read = DateRange { from: day(3, 1), to: None };
    let shortened = AccountData { read_range: Some(read), ..data(vec![remote("A", -1, BookingStatus::Booked)]) };

    let outcomes = batches(&plans[0], vec![result_for(&plans[0].accounts[0], Ok(shortened))], Timestamp(1), TODAY);

    let outcome = &outcomes.unwrap()[0];
    assert_eq!(outcome.notes, SyncNotes { kept_since: Some(day(3, 1)), ..SyncNotes::default() });
    let transactions = outcome.result.as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!((transactions.from, transactions.to, transactions.complete), (day(3, 1), TODAY, true));
}

#[test]
fn an_incomplete_result_is_applied_as_such_and_noted() {
    let mut f = fixture();
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), everything());
    let partial = AccountData {
        incomplete: true,
        ..data(vec![remote("A", -1, BookingStatus::Booked), remote("B", -2, BookingStatus::Pending)])
    };
    let outcomes = batches(&plans[0], vec![result_for(&plans[0].accounts[0], Ok(partial))], Timestamp(1), TODAY);

    let reports = apply(&mut f.db, outcomes.unwrap());

    assert_eq!(reports[0].notes, SyncNotes { incomplete: true, ..SyncNotes::default() });
    assert_eq!(reports[0].result.as_ref().unwrap().new_transactions, 1, "the booked entry only");
    assert_eq!(f.db.account_link(f.giro).unwrap().synced_through, None, "synced again next time");
}

#[test]
fn results_that_dont_answer_the_plan_are_refused() {
    let f = fixture();
    let plans = plan(&f.db, SyncScope::Connection(f.first), options(), everything());
    let ok = |planned: &PlannedAccount| result_for(planned, Ok(data(vec![])));
    let accounts = &plans[0].accounts;

    let too_few = vec![ok(&accounts[0])];
    let swapped = vec![ok(&accounts[1]), ok(&accounts[0])];
    for results in [too_few, swapped] {
        let error = batches(&plans[0], results, Timestamp(1), TODAY).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::Protocol);
    }

    let balances_only = SupportedOperations { balances: true, ..SupportedOperations::default() };
    let plans = plan(&f.db, SyncScope::Account(f.giro), options(), balances_only);
    let unrequested = vec![result_for(&plans[0].accounts[0], Ok(data(vec![])))];
    assert!(batches(&plans[0], unrequested, Timestamp(1), TODAY).is_err(), "transactions weren't asked for");
}

#[test]
fn applying_keeps_going_past_failed_accounts() {
    let mut f = fixture();
    let plans = plan(&f.db, SyncScope::All, options(), everything());
    let first: Vec<_> = vec![
        result_for(&plans[0].accounts[0], Ok(data(vec![remote("A", -1, BookingStatus::Booked)]))),
        result_for(&plans[0].accounts[1], Err(BankError::new(BankErrorKind::Network, "lost"))),
    ];
    let second = vec![result_for(&plans[1].accounts[0], Ok(data(vec![remote("C", -3, BookingStatus::Booked)])))];
    let mut outcomes = batches(&plans[0], first, Timestamp(5), TODAY).unwrap();
    outcomes.extend(batches(&plans[1], second, Timestamp(5), TODAY).unwrap());
    // The card account was removed while the data was being fetched.
    f.db.remove_account(f.card);

    let reports = apply(&mut f.db, outcomes);

    assert_eq!(reports.len(), 3);
    let summary = reports[0].result.as_ref().unwrap();
    assert_eq!((summary.new_transactions, summary.balance), (1, BalanceUpdate::Updated));
    assert!(matches!(reports[1].result, Err(AccountFailure::Bank(ref e)) if e.kind == BankErrorKind::Network));
    assert_eq!(reports[2].result, Err(AccountFailure::Database(SyncError::UnknownAccount(f.card))));
    let giro_tx: Vec<_> = f.db.transactions.iter().filter(|tx| tx.account_id == f.giro).collect();
    assert_eq!(giro_tx.len(), 1);
    assert_eq!(giro_tx[0].provenance.source, TransactionSource::BankSync { connection_id: f.first });
    assert_eq!(f.db.account(f.giro).unwrap().balance, eur(12_345));
    assert_eq!(f.db.account_link(f.savings).unwrap().last_sync, None, "a failed account isn't marked synced");
    assert_eq!(f.db.account_link(f.giro).unwrap().synced_through, Some(TODAY));
}
