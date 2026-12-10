/* sync.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Balance and transaction sync, backend-neutral: which accounts to fetch
//! and for which dates ([`plan`]), the request for one connection
//! ([`ConnectionPlan::request`]), turning the backend's per-account results
//! into the database's [`SyncBatch`]es ([`batches`]) and applying them
//! ([`apply`]). The app runs one [`ConnectionPlan`] per helper run; the
//! database rules (duplicates, pending entries, balances) are in
//! [`kontofux_core::Database::apply_sync_batch`].

use kontofux_core::{
    AccountLink, AccountServices, Availability, BankConnection, Database, Date, SyncBalance, SyncBatch, SyncError,
    SyncSummary, SyncedTransactions, Timestamp, Transaction, TransactionProvenance,
};

use kontofux_banking::error::{BankError, BankErrorKind};
use kontofux_banking::protocol::Request;
use kontofux_banking::types::{
    AccountData, AccountFetch, AccountFetchResult, AccountRef, Balance, ConnectionRef, DateRange, FetchRequest,
    RemoteTransaction, SupportedOperations,
};

/// How many days before the end of the last successful sync the next one
/// starts: banks book with a delay and sometimes backdate bookings, so the
/// days just before the last sync are fetched again (duplicates are
/// recognised and skipped).
pub const OVERLAP_DAYS: i64 = 10;

/// How many days (including today) the first sync of an account fetches.
/// Many banks ask for a TAN for transactions older than 90 days (PSD2), so
/// this stays within that; older ones can be requested explicitly
/// ([`SyncOptions::history_from`]).
pub const FIRST_SYNC_DAYS: i64 = 90;

/// Which accounts to sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncScope {
    /// Every linked account of every connection.
    All,
    /// Every linked account of one connection.
    Connection(u64),
    /// One linked account.
    Account(u64),
}

/// Parameters of a sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncOptions {
    /// Today's (local) date: the end of every range.
    pub today: Date,
    /// Fetch transactions from this day on at least, e.g. to fill in older
    /// history; the bank may ask for a TAN for that.
    pub history_from: Option<Date>,
}

/// One account to fetch, see [`ConnectionPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedAccount {
    pub account_id: u64,
    pub fetch: AccountFetch,
}

/// What to fetch through one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionPlan {
    pub connection_id: u64,
    pub connection: ConnectionRef,
    pub accounts: Vec<PlannedAccount>,
}

impl ConnectionPlan {
    /// The bank service request for this plan.
    pub fn request(&self) -> Request {
        Request::FetchAccountData {
            connection: self.connection.clone(),
            fetch: FetchRequest { accounts: self.accounts.iter().map(|a| a.fetch.clone()).collect() },
        }
    }
}

/// What to fetch for `scope`: one plan per connection that has linked
/// accounts in scope, with the balances and transactions `operations`
/// allows and the bank offers the account (as its link's services say;
/// everything is tried while they are unknown). Empty if there is nothing
/// to fetch.
pub fn plan(
    database: &Database,
    scope: SyncScope,
    options: SyncOptions,
    operations: SupportedOperations,
) -> Vec<ConnectionPlan> {
    if !operations.balances && !operations.transactions {
        return Vec::new();
    }
    database
        .bank_connections
        .iter()
        .filter(|connection| match scope {
            SyncScope::All | SyncScope::Account(_) => true,
            SyncScope::Connection(id) => connection.id == id,
        })
        .filter_map(|connection| {
            let accounts: Vec<PlannedAccount> = database
                .account_links_of(connection.id)
                .filter(|link| database.account(link.account_id).is_some())
                .filter(|link| match scope {
                    SyncScope::Account(id) => link.account_id == id,
                    SyncScope::All | SyncScope::Connection(_) => true,
                })
                .filter_map(|link| {
                    let offered = |service: fn(&AccountServices) -> Availability| {
                        link.services.as_ref().is_none_or(|services| service(services).is_usable())
                    };
                    let balances = operations.balances && offered(|services| services.balance);
                    let transactions = operations.transactions && offered(|services| services.transactions);
                    (balances || transactions).then(|| PlannedAccount {
                        account_id: link.account_id,
                        fetch: AccountFetch {
                            account: account_ref(connection, link),
                            balances,
                            transactions: transactions.then(|| {
                                transaction_range(link, database.oldest_synced_pending(link.account_id), options)
                            }),
                        },
                    })
                })
                .collect();
            (!accounts.is_empty()).then(|| ConnectionPlan {
                connection_id: connection.id,
                connection: ConnectionRef {
                    kind: connection.kind.clone(),
                    backend_ref: connection.backend_ref.clone(),
                },
                accounts,
            })
        })
        .collect()
}

pub(crate) fn account_ref(connection: &BankConnection, link: &AccountLink) -> AccountRef {
    let kontofux_core::ConnectionKind::FinTsPinTan(settings) = &connection.kind;
    AccountRef {
        backend_ref: link.backend_ref.clone(),
        iban: link.iban.clone(),
        account_number: link.account_number.clone(),
        sub_account_id: link.sub_account_id.clone(),
        bank_code: Some(settings.bank_code.clone()),
    }
}

/// The transactions to fetch for a linked account: from [`OVERLAP_DAYS`]
/// before the end of its last sync (the last [`FIRST_SYNC_DAYS`] days for
/// the first one) until today — reaching back to its oldest stored pending
/// entry, so that gets replaced, as long as that stays within the first
/// sync's range, and to `history_from` if given.
pub fn transaction_range(link: &AccountLink, oldest_pending: Option<Date>, options: SyncOptions) -> DateRange {
    let today = options.today;
    let default_from = today.add_days(1 - FIRST_SYNC_DAYS);
    let mut from = link.synced_through.map_or(default_from, |through| through.add_days(-OVERLAP_DAYS));
    if let Some(pending) = oldest_pending.filter(|pending| *pending >= default_from) {
        from = from.min(pending);
    }
    if let Some(history) = options.history_from {
        from = from.min(history);
    }
    DateRange { from: from.min(today), to: Some(today) }
}

/// The fetch result for one planned account, as the database takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSyncOutcome {
    pub account_id: u64,
    pub result: Result<SyncBatch, BankError>,
    pub notes: SyncNotes,
}

/// What the user should know about the transactions of a sync that
/// worked, even though nothing failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncNotes {
    /// See [`kontofux_banking::AccountData::skipped_entries`].
    pub skipped_entries: u32,
    /// The bank reported fewer transactions than it holds
    /// ([`kontofux_banking::AccountData::incomplete`]): its booked entries
    /// were taken, the range is synced again next time.
    pub incomplete: bool,
    /// The bank reported transactions only from this day on, later than
    /// asked: it keeps them for a limited time only.
    pub kept_since: Option<Date>,
}

impl SyncNotes {
    /// The notes of `data`, fetched for `fetch`.
    fn of(fetch: &AccountFetch, data: &AccountData) -> Self {
        let kept_since = fetch
            .transactions
            .zip(data.read_range)
            .and_then(|(asked, read)| (read.from > asked.from).then_some(read.from));
        Self { skipped_entries: data.skipped_entries, incomplete: data.incomplete, kept_since }
    }
}

/// Pairs the backend's results with the planned accounts and turns
/// successful ones into [`SyncBatch`]es. Fails (as a protocol error) if
/// the results don't answer the plan's accounts one by one.
pub fn batches(
    plan: &ConnectionPlan,
    results: Vec<AccountFetchResult>,
    fetched_at: Timestamp,
    fetched_on: Date,
) -> Result<Vec<AccountSyncOutcome>, BankError> {
    if results.len() != plan.accounts.len()
        || results.iter().zip(&plan.accounts).any(|(result, planned)| !result.answers(&planned.fetch))
    {
        return Err(BankError::new(BankErrorKind::Protocol, "the account data doesn't match the accounts requested"));
    }
    Ok(results
        .into_iter()
        .zip(&plan.accounts)
        .map(|(result, planned)| {
            let notes = result
                .outcome
                .as_ref()
                .map_or_else(|_| SyncNotes::default(), |data| SyncNotes::of(&planned.fetch, data));
            let result = result.outcome.map(|data| {
                // `answers` holds the range to the transactions.
                let read = data.read_range.or(planned.fetch.transactions);
                SyncBatch {
                    connection_id: plan.connection_id,
                    account_id: planned.account_id,
                    fetched_at,
                    fetched_on,
                    booked_balance: data.booked_balance.map(sync_balance),
                    available_balance: data.available_balance.map(sync_balance),
                    transactions: read.zip(data.transactions).map(|(range, entries)| SyncedTransactions {
                        from: range.from,
                        to: range.to.unwrap_or(fetched_on),
                        entries: entries.into_iter().map(to_transaction).collect(),
                        complete: !data.incomplete,
                    }),
                    holdings: None,
                    security_movements: None,
                }
            });
            AccountSyncOutcome { account_id: planned.account_id, result, notes }
        })
        .collect())
}

fn sync_balance(balance: Balance) -> SyncBalance {
    SyncBalance { amount: balance.amount, date: balance.date }
}

/// A bank's booking as a (not yet stored) Kontofux transaction.
pub fn to_transaction(remote: RemoteTransaction) -> Transaction {
    Transaction {
        counterparty: remote.counterparty_name.unwrap_or_default(),
        purpose: remote.purpose,
        amount: remote.amount,
        booking_date: remote.booking_date,
        value_date: remote.value_date,
        status: remote.status,
        counterparty_iban: remote.counterparty_iban,
        counterparty_bic: remote.counterparty_bic,
        mandate_reference: remote.mandate_reference,
        creditor_id: remote.creditor_id,
        end_to_end_reference: remote.end_to_end_reference,
        customer_reference: remote.customer_reference,
        purpose_code: remote.purpose_code,
        transaction_code: remote.transaction_code,
        booking_key: remote.booking_key,
        booking_text: remote.booking_text,
        text_key_extension: remote.text_key_extension,
        primanota_number: remote.primanota_number,
        batch_reference: remote.batch_reference,
        return_reason: remote.return_reason,
        provenance: TransactionProvenance {
            bank_ref: remote.bank_ref,
            external_id: remote.external_id,
            ..TransactionProvenance::default()
        },
        ..Transaction::default()
    }
}

/// Why an account was not updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountFailure {
    /// The bank or backend failed for this account.
    Bank(BankError),
    /// The database refused the data (the account was removed or unlinked
    /// meanwhile).
    Database(SyncError),
}

/// What a sync did to one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountReport {
    pub account_id: u64,
    pub result: Result<SyncSummary, AccountFailure>,
    /// Meaningful where `result` is `Ok`.
    pub notes: SyncNotes,
}

/// Applies the successful outcomes to the database, each on its own: one
/// failing account doesn't keep the others from being updated.
pub fn apply(database: &mut Database, outcomes: Vec<AccountSyncOutcome>) -> Vec<AccountReport> {
    outcomes
        .into_iter()
        .map(|outcome| AccountReport {
            account_id: outcome.account_id,
            result: outcome
                .result
                .map_err(AccountFailure::Bank)
                .and_then(|batch| database.apply_sync_batch(batch).map_err(AccountFailure::Database)),
            notes: outcome.notes,
        })
        .collect()
}

#[cfg(test)]
mod tests;
