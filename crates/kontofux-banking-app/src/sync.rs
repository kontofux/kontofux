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
//! database rules (duplicates, pending entries, balances, a depot's
//! snapshots and entries) are in
//! [`kontofux_core::Database::apply_sync_batch`].
//!
//! A securities account (depot) is synced for its holdings and its
//! movements, never for balances or transactions; its movements from the
//! end of its last complete read of them on, like transactions, but never
//! from further back than a first sync unless asked for that depot
//! ([`depot_movement_range`]). A depot whose holdings need a TAN every time
//! is left out of "sync all" (it would ask for a TAN on every sync) and
//! synced only on its own or with its connection. Where only the movements
//! need one, "sync all" reads the holdings and leaves out the movements:
//! the backend decides that when it reads them, by what the bank says then
//! ([`ConnectionPlan::movements_without_tan`]). A linked account without
//! transactions for which the bank offers holdings is synced as a depot,
//! and becomes one once the bank reports a position or movement for it.
//!
//! The electronic statements an account's schedule has due come along in
//! the same request ([`ConnectionPlan::statements`], see
//! [`crate::statements`]): one login, one PIN. They never ask for a TAN, and
//! whatever becomes of them, the account data count as they are. So do the
//! lists of the orders the bank holds for the accounts read
//! ([`ConnectionPlan::held_orders`], see [`crate::held_orders`]), and the
//! question whether instant transfers sent from them arrived
//! ([`ConnectionPlan::instant_orders`], see [`crate::instant_orders`]).

use kontofux_core::depot::merge::{
    MovementDirection, MovementIndicator, SyncHoldings, SyncMovement, SyncPosition, SyncSecurity, SyncedMovements,
};
use kontofux_core::{
    AccountLink, AccountServices, AccountType, Availability, BankConnection, BankStatement, Database, Date,
    SyncBalance, SyncBatch, SyncError, SyncSummary, SyncedTransactions, Timestamp, Transaction, TransactionProvenance,
};

use kontofux_banking::error::{BankError, BankErrorKind};
use kontofux_banking::protocol::Request;
use kontofux_banking::types::{
    self as remote, AccountData, AccountFetch, AccountFetchResult, AccountRef, Balance, ConnectionRef, DateRange,
    FetchRequest, RemoteDepotMovements, RemoteHoldings, RemoteSecurity, RemoteSecurityMovement, RemoteStatement,
    RemoteTransaction, SupportedOperations,
};
use kontofux_banking::InstantOrder;

use crate::held_orders::{self, PlannedHeldOrders};
use crate::instant_orders;
use crate::reference;
use crate::statements::{planned_with_sync, PlannedStatements};

/// How many days before the end of the last successful sync the next one
/// starts: banks book with a delay and sometimes backdate bookings, so the
/// days just before the last sync are fetched again (duplicates are
/// recognised and skipped).
pub const OVERLAP_DAYS: i64 = 10;

/// How many days (including today) the first sync of an account fetches
/// (transactions, or a depot's movements). Many banks ask for a TAN for
/// transactions older than 90 days (PSD2), so this stays within that;
/// older ones can be requested explicitly ([`SyncOptions::history_from`]).
/// Kept in core: how far back a balance is known counts on it.
pub const FIRST_SYNC_DAYS: i64 = kontofux_core::FIRST_SYNC_DAYS;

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
    /// Fetch transactions (a depot's movements) from this day on at least,
    /// e.g. to fill in older history; the bank may ask for a TAN for that.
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
    /// The lists of the orders the bank holds that are fetched along, for
    /// some of `accounts`.
    pub held_orders: Vec<PlannedHeldOrders>,
    /// The instant transfers sent from some of `accounts` whose status is
    /// asked along.
    pub instant_orders: Vec<InstantOrder>,
    /// The accounts whose electronic statements are fetched along.
    pub statements: Vec<PlannedStatements>,
    /// Leave out the movements of securities accounts whose bank asks for a
    /// TAN for them.
    pub movements_without_tan: bool,
}

impl ConnectionPlan {
    /// The bank service request for this plan.
    pub fn request(&self) -> Request {
        Request::FetchAccountData {
            connection: self.connection.clone(),
            fetch: FetchRequest {
                accounts: self.accounts.iter().map(|a| a.fetch.clone()).collect(),
                held_orders: self.held_orders.iter().map(|planned| planned.fetch.clone()).collect(),
                instant_orders: self.instant_orders.clone(),
                statements: self.statements.iter().map(|planned| planned.account.clone()).collect(),
                movements_without_tan: self.movements_without_tan,
            },
        }
    }
}

/// What to fetch for `scope`: one plan per connection that has linked
/// accounts in scope (for [`SyncScope::All`] no plugin connection: plugins
/// don't run yet, a sync of one fails on its own), with the data `operations` allows and the bank
/// offers the account (as its link's services say; everything is tried
/// while they are unknown), and the statements due by the accounts'
/// schedules, also where nothing else is to be fetched. With an account's
/// balances or transactions come the lists of the orders the bank holds for
/// it ([`held_orders::planned`]) and the question about its instant transfers
/// ([`instant_orders::planned`]). A sync for older transactions
/// ([`SyncOptions::history_from`]) brings none of these, nor statements.
/// Empty if there is nothing to fetch.
pub fn plan(
    database: &Database,
    scope: SyncScope,
    options: SyncOptions,
    operations: SupportedOperations,
) -> Vec<ConnectionPlan> {
    let in_scope = |link: &AccountLink| match scope {
        SyncScope::Account(id) => link.account_id == id,
        SyncScope::All | SyncScope::Connection(_) => true,
    };
    database
        .bank_connections
        .iter()
        .filter(|connection| match scope {
            SyncScope::All => connection.kind.plugin().is_none(),
            SyncScope::Account(_) => true,
            SyncScope::Connection(id) => connection.id == id,
        })
        .filter_map(|connection| {
            let accounts: Vec<PlannedAccount> = database
                .account_links_of(connection.id)
                .filter(|link| in_scope(link))
                .filter_map(|link| {
                    let fetch = account_fetch(database, connection, link, scope, options, operations)?;
                    Some(PlannedAccount { account_id: link.account_id, fetch })
                })
                .collect();
            // Whose orders are asked about along: not a depot's.
            let paying: Vec<&PlannedAccount> = accounts
                .iter()
                .filter(|_| options.history_from.is_none())
                .filter(|planned| planned.fetch.balances || planned.fetch.transactions.is_some())
                .collect();
            let held_orders = paying
                .iter()
                .filter_map(|planned| database.account_link(planned.account_id))
                .filter_map(|link| held_orders::planned(database, connection, link, options.today, operations))
                .collect();
            let instant_orders = if operations.instant_transfers && connection.kind.plugin().is_none() {
                instant_orders::planned(database, &paying, options.today)
            } else {
                Vec::new()
            };
            let statements = if operations.statements && options.history_from.is_none() {
                planned_with_sync(database, connection, options.today, in_scope)
            } else {
                Vec::new()
            };
            (!accounts.is_empty() || !statements.is_empty()).then(|| ConnectionPlan {
                connection_id: connection.id,
                connection: ConnectionRef {
                    kind: connection.kind.clone(),
                    backend_ref: connection.backend_ref.clone(),
                },
                accounts,
                held_orders,
                instant_orders,
                statements,
                movements_without_tan: scope == SyncScope::All,
            })
        })
        .collect()
}

/// What to fetch for the linked account of `link`, if anything.
fn account_fetch(
    database: &Database,
    connection: &BankConnection,
    link: &AccountLink,
    scope: SyncScope,
    options: SyncOptions,
    operations: SupportedOperations,
) -> Option<AccountFetch> {
    database.account(link.account_id)?;
    let offered = |service: fn(&AccountServices) -> Availability| {
        link.services.as_ref().is_none_or(|services| service(services).is_usable())
    };
    let account_ref = account_ref(connection, link);
    if is_synced_as_depot(database, link) {
        if scope == SyncScope::All && holdings_need_tan(link) {
            return None;
        }
        let holdings = operations.holdings && offered(|services| services.holdings);
        let movements = operations.depot_movements && offered(|services| services.depot_movements);
        // Older movements only for the depot they were asked for, not for
        // every depot of a connection whose older transactions were.
        let options = if scope == SyncScope::Account(link.account_id) {
            options
        } else {
            SyncOptions { history_from: None, ..options }
        };
        return (holdings || movements).then(|| AccountFetch {
            account: account_ref,
            balances: false,
            transactions: None,
            holdings,
            pending_list: false,
            depot_movements: movements.then(|| depot_movement_range(link, options)),
        });
    }
    let balances = operations.balances && offered(|services| services.balance);
    let transactions = operations.transactions && offered(|services| services.transactions);
    (balances || transactions).then(|| AccountFetch {
        account: account_ref,
        balances,
        transactions: transactions.then(|| {
            let oldest_pending = database.oldest_synced_pending(link.account_id);
            let range = transaction_range(link, oldest_pending, database.reads_bookings_from(link), options);
            // A bank's today may be the user's tomorrow: an end the bank takes
            // for past leaves out its latest entries, and what is pending. A
            // plugin gets the end it always got.
            let ends_open = connection.kind.plugin().is_none();
            DateRange { to: range.to.filter(|_| !ends_open), ..range }
        }),
        holdings: false,
        // Not for a while after the bank refused it or ended the dialog.
        pending_list: transactions && database.asks_for_pending_list(link, options.today),
        depot_movements: None,
    })
}

/// The linked securities accounts that "Sync All" (`scope`
/// [`SyncScope::All`]) leaves out because their bank asks for a TAN for
/// their holdings every time; they are synced only on their own or with
/// their connection. Empty for any other scope.
pub fn left_out_for_tan(database: &Database, scope: SyncScope) -> Vec<u64> {
    if scope != SyncScope::All {
        return Vec::new();
    }
    database
        .account_links
        .iter()
        .filter(|link| holdings_need_tan(link) && is_synced_as_depot(database, link))
        .map(|link| link.account_id)
        .collect()
}

/// Whether the linked account of `link` is synced as a securities account:
/// it is one, or becomes one ([`becomes_depot`]).
fn is_synced_as_depot(database: &Database, link: &AccountLink) -> bool {
    database.account(link.account_id).is_some_and(|account| account.account_type == AccountType::Depot)
        || becomes_depot(database, link)
}

/// Whether the bank asks for a TAN every time it sends the holdings of the
/// linked account of `link`.
fn holdings_need_tan(link: &AccountLink) -> bool {
    link.services.as_ref().is_some_and(|services| services.holdings_tan_required)
}

/// Whether the linked account of `link`, which isn't a depot, is synced as
/// one (and becomes one): the bank says it offers holdings for it, and it
/// has no transactions. Only an explicit offer counts: where the bank
/// leaves it open, every account would look like a depot.
fn becomes_depot(database: &Database, link: &AccountLink) -> bool {
    link.services.as_ref().is_some_and(|services| services.holdings == Availability::Offered)
        && !database.transactions.iter().any(|transaction| transaction.account_id == link.account_id)
}

/// How a request names the account of `link`, a link of `connection`.
pub fn account_ref(connection: &BankConnection, link: &AccountLink) -> AccountRef {
    AccountRef {
        backend_ref: link.backend_ref.clone(),
        iban: link.iban.clone(),
        account_number: link.account_number.clone(),
        sub_account_id: link.sub_account_id.clone(),
        bank_code: connection.kind.fints().map(|settings| settings.bank_code.clone()),
    }
}

/// The transactions to fetch for a linked account: from [`OVERLAP_DAYS`]
/// before the end of its last sync (the last [`FIRST_SYNC_DAYS`] days for
/// the first one) until today — reaching back to its oldest stored pending
/// entry, so that gets replaced, as long as that stays within the first
/// sync's range, and to `history_from` if given. Once after an update that
/// keeps more of what banks say, it reads the first sync's range again
/// ([`AccountLink::backfill_due`], until a read is complete). A link that
/// took its account over from another source goes on as if it had synced
/// the day before its first one, and never asks for the days before
/// `reads_from` ([`kontofux_core::Database::reads_bookings_from`]). As long
/// as that is before its first day, its syncs compare the days since then
/// with the account's bookings, so each reads all of them, but no more than
/// the first sync's range for it alone.
pub fn transaction_range(
    link: &AccountLink,
    oldest_pending: Option<Date>,
    reads_from: Option<Date>,
    options: SyncOptions,
) -> DateRange {
    let first_sync_from = options.today.add_days(1 - FIRST_SYNC_DAYS);
    let reach_back = match link.backfill_due {
        true => Some(first_sync_from),
        false => oldest_pending.filter(|pending| *pending >= first_sync_from),
    };
    let synced_through = link.synced_through.or_else(|| link.source_start.map(|start| start.add_days(-1)));
    let range = sync_range(synced_through, reach_back, options);
    let Some(first) = reads_from else { return range };
    let compares = link.source_start.is_some_and(|start| first < start);
    let from = match compares {
        // Older days are read anyway: these needn't be cut short.
        true if range.from < first_sync_from => range.from.min(first),
        true => range.from.min(first.max(first_sync_from)),
        false => range.from,
    };
    DateRange { from: from.max(first).min(options.today), ..range }
}

/// The movements to fetch for a linked depot: from [`OVERLAP_DAYS`] before
/// the end of its last complete read of them (the last [`FIRST_SYNC_DAYS`]
/// days for the first one) until today, and from `history_from` if given.
/// Without `history_from` it never starts before the last
/// [`FIRST_SYNC_DAYS`] days, so an automatic sync asks for no TAN for older
/// movements, even after a long pause or reads that never completed;
/// older ones are fetched when asked for. All of those days are read again
/// once after an update, as for [`transaction_range`].
pub fn depot_movement_range(link: &AccountLink, options: SyncOptions) -> DateRange {
    let first_sync_from = options.today.add_days(1 - FIRST_SYNC_DAYS);
    let range = sync_range(link.depot_synced_through, link.backfill_due.then_some(first_sync_from), options);
    if options.history_from.is_some() {
        return range;
    }
    DateRange { from: range.from.max(first_sync_from), ..range }
}

/// From [`OVERLAP_DAYS`] before `synced_through` (the last
/// [`FIRST_SYNC_DAYS`] days without it), or the earlier `reach_back` or
/// `history_from`, until today.
fn sync_range(synced_through: Option<Date>, reach_back: Option<Date>, options: SyncOptions) -> DateRange {
    let today = options.today;
    let mut from =
        synced_through.map_or(today.add_days(1 - FIRST_SYNC_DAYS), |through| through.add_days(-OVERLAP_DAYS));
    for earlier in [reach_back, options.history_from].into_iter().flatten() {
        from = from.min(earlier);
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

/// What the user should know about the data of a sync that worked, even
/// though nothing failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncNotes {
    /// See [`kontofux_banking::AccountData::skipped_entries`]; with the
    /// positions and movements of a depot the backend left out.
    pub skipped_entries: u32,
    /// The bank reported fewer transactions than it holds
    /// ([`kontofux_banking::AccountData::incomplete`]): its booked entries
    /// were taken, the range is synced again next time.
    pub incomplete: bool,
    /// The bank reported transactions only from this day on, later than
    /// asked: it keeps them for a limited time only.
    pub kept_since: Option<Date>,
    /// The bank reported a depot's holdings or movements incompletely:
    /// what it sent was taken, the movements are synced again next time.
    pub depot_incomplete: bool,
    /// The securities account's movements were left out: its bank asks for a
    /// TAN for them every time ([`ConnectionPlan::movements_without_tan`]).
    pub movements_left_out: bool,
}

impl SyncNotes {
    /// The notes of `data`, fetched for `fetch`.
    fn of(fetch: &AccountFetch, data: &AccountData) -> Self {
        // Only for transactions: the period a bank names for a depot's
        // movements may start at the first movement.
        let kept_since = fetch
            .transactions
            .zip(data.read_range)
            .and_then(|(asked, read)| (read.from > asked.from).then_some(read.from));
        let holdings = data.holdings.as_ref();
        let movements = data.depot_movements.as_ref();
        let skipped = [holdings.map(|h| h.skipped), movements.map(|m| m.skipped)].into_iter().flatten();
        Self {
            skipped_entries: skipped.fold(data.skipped_entries, u32::saturating_add),
            incomplete: data.incomplete,
            kept_since,
            depot_incomplete: holdings.is_some_and(|h| h.incomplete) || movements.is_some_and(|m| m.incomplete),
            movements_left_out: data.movements_need_tan && movements.is_none(),
        }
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
                    balance_details: data.balance_details,
                    statements: data.statements.into_iter().map(sync_statement).collect(),
                    transactions: read.zip(data.transactions).map(|(range, entries)| SyncedTransactions {
                        from: range.from,
                        to: range.to.unwrap_or(fetched_on),
                        entries: entries.into_iter().map(to_transaction).collect(),
                        complete: !data.incomplete,
                        pending: data.pending,
                        pending_list_failure: data.pending_list_failure,
                        unreadable: data.skipped_entries > 0,
                    }),
                    holdings: data.holdings.map(sync_holdings),
                    security_movements: data.depot_movements.map(|movements| sync_movements(movements, fetched_on)),
                    movements_need_tan: planned.fetch.depot_movements.map(|_| data.movements_need_tan),
                }
            });
            AccountSyncOutcome { account_id: planned.account_id, result, notes }
        })
        .collect())
}

fn sync_balance(balance: Balance) -> SyncBalance {
    SyncBalance { amount: balance.amount, date: balance.date }
}

/// What a statement says beyond its transactions, as the database takes it.
pub(crate) fn sync_statement(statement: RemoteStatement) -> BankStatement {
    BankStatement { day: statement.day, extras: statement.extras }
}

/// A depot's holdings as the database takes them: complete only if the
/// backend left nothing out.
pub fn sync_holdings(holdings: RemoteHoldings) -> SyncHoldings {
    SyncHoldings {
        as_of: holdings.as_of,
        as_of_minutes: holdings.as_of_minutes,
        total_value: holdings.total_value,
        complete: !holdings.incomplete && holdings.skipped == 0,
        positions: holdings
            .positions
            .into_iter()
            .map(|position| SyncPosition {
                security: sync_security(position.security),
                quantity: position.quantity,
                price: position.price,
                price_date: position.price_date,
                market_values: position.market_values,
                cost_price: position.cost_price,
                purchase_date: position.purchase_date,
                extras: position.extras,
            })
            .collect(),
        extras: holdings.extras,
    }
}

/// A depot's movements as the database takes them, fetched on
/// `fetched_on` (the end of a range the bank left open): complete unless
/// the bank's answer was (the backend says so). Movements the backend
/// couldn't use are counted in the sync's notes, but don't make it
/// incomplete: they would be left out again on every sync, and the range
/// would never advance.
pub fn sync_movements(movements: RemoteDepotMovements, fetched_on: Date) -> SyncedMovements {
    SyncedMovements {
        from: movements.read_range.from,
        to: movements.read_range.to.unwrap_or(fetched_on),
        complete: !movements.incomplete,
        entries: movements.entries.into_iter().map(sync_movement).collect(),
        statements: movements.statements.into_iter().map(sync_statement).collect(),
    }
}

fn sync_movement(movement: RemoteSecurityMovement) -> SyncMovement {
    SyncMovement {
        security: sync_security(movement.security),
        direction: match movement.direction {
            remote::MovementDirection::Receipt => MovementDirection::Receipt,
            remote::MovementDirection::Delivery => MovementDirection::Delivery,
        },
        indicator: match movement.indicator {
            remote::MovementIndicator::Settlement => MovementIndicator::Settlement,
            remote::MovementIndicator::CorporateAction => MovementIndicator::CorporateAction,
            remote::MovementIndicator::Collateral => MovementIndicator::Collateral,
            remote::MovementIndicator::Lending => MovementIndicator::Lending,
            remote::MovementIndicator::Other => MovementIndicator::Other,
        },
        quantity: movement.quantity,
        settlement: movement.settlement,
        price: movement.price,
        trade_date: movement.trade_date,
        settlement_date: movement.settlement_date,
        reversal: movement.reversal,
        narrative: movement.narrative,
        extras: movement.extras,
    }
}

fn sync_security(security: RemoteSecurity) -> SyncSecurity {
    SyncSecurity {
        isin: security.isin,
        wkn: security.wkn,
        name: security.name,
        type_code: security.type_code,
        extras: security.extras,
    }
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
        extras: remote.extras,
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
/// failing account doesn't keep the others from being updated. A depot
/// (also one the sync just made one) or savings account that never had a
/// reference account gets its connection's only checking account, as at
/// setup ([`reference::preset`]).
pub fn apply(database: &mut Database, outcomes: Vec<AccountSyncOutcome>) -> Vec<AccountReport> {
    outcomes
        .into_iter()
        .map(|outcome| {
            let result = outcome.result.map_err(AccountFailure::Bank).and_then(|batch| {
                let connection_id = batch.connection_id;
                let summary = database.apply_sync_batch(batch).map_err(AccountFailure::Database)?;
                reference::preset(database, outcome.account_id, connection_id);
                Ok(summary)
            });
            AccountReport { account_id: outcome.account_id, result, notes: outcome.notes }
        })
        .collect()
}

#[cfg(test)]
mod tests;
