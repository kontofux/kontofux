/* sync.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Applying fetched bank data to the database: duplicate detection, pending
// entries, balances. Shared by bank sync (`Database::apply_sync_batch`) and
// file import (`Database::import_transactions`), so both recognise the same
// bookings the same way. See docs/architecture.md, "Sync and duplicate
// detection".
//
// The rules, in short:
//
// - A booking is a duplicate of a stored one with the same bank reference
//   that refers to the same booking: the same booking date and amount, or
//   the same original content (fingerprint key, which survives the user
//   editing the stored one). Banks reuse references (per-statement entry
//   numbers, MT940 references), so a reference alone never discards a
//   booking. One without a usable reference, or whose reference is unknown
//   or refers to another booking, is a
//   duplicate of a stored booking *without* a reference that has the same
//   fingerprint and occurrence index (see `fingerprint`). Duplicates are
//   skipped: the stored transaction, including everything the user changed
//   on it, stays as it is.
// - Across sources (a CAMT file and a FinTS sync, say) references differ
//   and texts may be wrapped differently, so a booked entry not recognised
//   that way is also a duplicate of a booked transaction from *another*
//   source with the same booking date, amount and either end-to-end
//   reference or whitespace-free purpose — but only if exactly one stored
//   transaction and exactly one entry of the batch have that key, and the
//   stored one isn't recognised by another entry already (`CrossSource`).
//   The counterparty's IBAN, or a direct debit's creditor id and mandate,
//   identify a booking only together with its date and amount, so they
//   count only where the booking is also the *only* one of that date and
//   amount on both sides.
//   Where in doubt the entry is kept: a visible duplicate the user can
//   delete is better than silently merging two real bookings.
// - Pending (not yet booked) entries from a bank sync or file are provisional: each
//   sync replaces those within its date range (and any a booked entry
//   supersedes) with what the bank reports now. The user's category,
//   comment, checkmark and attachments move to the entry that succeeds a
//   replaced one (the same entry still pending, or its booking); an edited
//   pending entry without a recognisable successor is kept rather than
//   deleted.
// - Manually entered transactions and booked entries are never removed. A
//   pending entry that a booking of a later batch clearly succeeds (same
//   bank reference nearby, same end-to-end reference and amount, same
//   content, or same amount and counterparty nearby) is replaced by it
//   wherever it is dated, also by a statement file (e.g. a camt.052 pending
//   entry by its camt.053 booking).
// - A booking from a bank or file that the user deleted is remembered
//   (`DismissedBooking`) and recognised like a stored one, so an overlapping
//   sync or re-import doesn't bring it back. It only stands for an entry of
//   the same status (a deleted pending entry doesn't hide its booking) and
//   the same occurrence (deleting one of two identical bookings keeps the
//   other, and a third identical one is new). A deleted booking also keeps
//   its cross-source keys, so the same booking from the other source (a
//   statement file after a sync, or the other way round) stays away too,
//   by the same conservative rules as a stored one. Only the most recent
//   `MAX_DISMISSED_PER_ACCOUNT` per account are kept.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::depot::merge::{HoldingsUpdate, SyncHoldings, SyncedMovements};
use crate::fingerprint::{FingerprintKey, OccurrenceCounter, TransactionFingerprint};
use crate::{AccountType, Database, Date, DismissedBooking, Money, Timestamp, Transaction, TransactionSource};

/// References banks put in place of a missing one; never used to recognise
/// a booking.
const PLACEHOLDER_REFERENCES: [&str; 3] = ["NONREF", "NOTPROVIDED", "NONE"];

/// How far (in days) a pending entry's date may lie from that of the
/// booking that succeeds it, for matching them by reference or
/// counterparty.
const MAX_PENDING_SHIFT_DAYS: i64 = 14;

/// How many deleted bookings are remembered per account; beyond that, those
/// with the oldest booking dates are forgotten (an overlapping sync only
/// reaches back weeks).
pub const MAX_DISMISSED_PER_ACCOUNT: usize = 1000;

/// A balance reported by the bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncBalance {
    pub amount: Money,
    /// The day the balance refers to, if the bank said.
    pub date: Option<Date>,
}

/// The transactions of one account the bank reported for a date range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedTransactions {
    /// First day of the range the bank reported (the bank may keep
    /// transactions for a limited time only, so it can be later than asked).
    pub from: Date,
    /// Last day of the range the bank reported.
    pub to: Date,
    /// Booked and pending entries in the bank's order. `id`, `account_id`,
    /// `provenance.source` and `provenance.fingerprint` are set when the
    /// batch is applied; user fields (category, comment, checkmark) are
    /// ignored.
    pub entries: Vec<Transaction>,
    /// Whether the bank reported everything it holds for the range. An
    /// incomplete report (entries the backend couldn't read, an answer cut
    /// short) can't tell which pending entries are gone, nor that the range
    /// is covered: only its booked entries are applied, no pending entry is
    /// replaced and the next sync covers the range again.
    pub complete: bool,
}

/// Everything fetched for one linked account in one sync, ready for
/// [`Database::apply_sync_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBatch {
    pub connection_id: u64,
    pub account_id: u64,
    /// When the data was fetched.
    pub fetched_at: Timestamp,
    /// The (local) calendar day of the fetch; the date of a balance the
    /// bank reported without one.
    pub fetched_on: Date,
    /// The booked balance, if fetched.
    pub booked_balance: Option<SyncBalance>,
    /// The balance including pending entries, if the bank reported one.
    pub available_balance: Option<SyncBalance>,
    /// The transactions, if they were fetched (ignored for a depot).
    pub transactions: Option<SyncedTransactions>,
    /// A depot's statement of holdings, if fetched.
    pub holdings: Option<SyncHoldings>,
    /// A depot's movements, if fetched.
    pub security_movements: Option<SyncedMovements>,
}

/// What happened to the account's balance in [`Database::apply_sync_batch`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BalanceUpdate {
    /// The bank's booked balance is now the account's balance.
    Updated,
    /// The bank reported no booked balance.
    #[default]
    NotReported,
    /// The bank's balance is in another currency than the account; it is
    /// never converted.
    CurrencyMismatch,
    /// The account already has a balance of a later date (e.g. from a
    /// statement import).
    Outdated,
}

/// What [`Database::apply_sync_batch`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncSummary {
    /// Entries not seen before (booked or pending).
    pub new_transactions: usize,
    /// Entries that succeed an earlier pending entry: it was booked, or is
    /// still pending.
    pub updated_pending: usize,
    /// Entries already stored (or deleted by the user) and therefore
    /// skipped.
    pub duplicates: usize,
    /// Earlier pending entries the bank no longer reports, removed.
    pub removed_pending: usize,
    /// Earlier pending entries the bank no longer reports, kept because
    /// the user changed them.
    pub kept_pending: usize,
    pub balance: BalanceUpdate,
    /// Sent payment orders whose booking arrived with this batch.
    pub reconciled_payments: usize,
    /// Of those, orders that were recorded as not executed: the booking
    /// shows they were (see [`crate::PaymentOrder::executed_despite`]).
    pub payments_executed_despite: usize,
    /// A depot's movements not seen before, stored as entries.
    pub new_security_entries: usize,
    /// Of the depot's movements, those that took the place of an entry the
    /// user had made for them.
    pub absorbed_security_entries: usize,
    /// Of the depot's entries, those the bank reversed.
    pub reversed_security_entries: usize,
    /// Of the depot's movements, those that couldn't be used.
    pub skipped_security_movements: usize,
    pub holdings: HoldingsUpdate,
    /// The account had no transactions and the bank reported depot data
    /// for it: it is a securities account now.
    pub converted_to_depot: bool,
}

/// Why a [`SyncBatch`] was not applied. Nothing is changed then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncError {
    /// The account doesn't exist (any more).
    UnknownAccount(u64),
    /// The account isn't linked to the connection (any more).
    NotLinked { account_id: u64, connection_id: u64 },
    /// The transactions' or movements' date range ends before it starts.
    InvalidRange,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::UnknownAccount(id) => write!(f, "account {id} doesn't exist"),
            SyncError::NotLinked { account_id, connection_id } => {
                write!(f, "account {account_id} is not linked to bank connection {connection_id}")
            }
            SyncError::InvalidRange => f.write_str("the date range ends before it starts"),
        }
    }
}

impl std::error::Error for SyncError {}

/// The result of merging a batch of bookings into an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MergeOutcome {
    pub(crate) inserted: usize,
    pub(crate) successors: usize,
    pub(crate) duplicates: usize,
    pub(crate) removed_pending: usize,
    pub(crate) kept_pending: usize,
}

impl Database {
    /// Applies what a bank sync fetched for one account: new transactions
    /// (see the module documentation for duplicates and pending entries),
    /// the bank's balances, and the account's sync progress.
    ///
    /// The bank's booked balance becomes the account's balance (with its
    /// date) unless it is in another currency or older than the balance
    /// the account already has; the available balance is stored along with
    /// it. The link's and connection's last sync time is updated: only call
    /// this for data that was fetched successfully.
    ///
    /// For a securities account, the holdings become its snapshot and its
    /// balance is their total (see `crate::depot`); the movements join its
    /// entries (`crate::depot::merge`), and only a complete read of them
    /// advances `depot_synced_through` (movements that can't be used are
    /// skipped and counted, but don't hold it back: they would be skipped
    /// again on every sync). A cash balance or transactions never change a
    /// depot. An account without transactions for which the bank reports
    /// at least one position or movement becomes a depot (an empty
    /// statement is no evidence of one, and changes nothing); one with
    /// transactions doesn't, and the depot data is left out.
    ///
    /// Fails, changing nothing, if the account or its link to the batch's
    /// connection no longer exists (it may have been removed while the
    /// data was being fetched).
    pub fn apply_sync_batch(&mut self, batch: SyncBatch) -> Result<SyncSummary, SyncError> {
        let SyncBatch {
            connection_id,
            account_id,
            fetched_at,
            fetched_on,
            booked_balance,
            available_balance,
            transactions,
            holdings,
            security_movements,
        } = batch;
        let currency = self.account(account_id).ok_or(SyncError::UnknownAccount(account_id))?.currency();
        if !self.account_links.iter().any(|l| l.account_id == account_id && l.connection_id == connection_id) {
            return Err(SyncError::NotLinked { account_id, connection_id });
        }
        if transactions.as_ref().is_some_and(|t| t.to < t.from)
            || security_movements.as_ref().is_some_and(|m| m.to < m.from)
        {
            return Err(SyncError::InvalidRange);
        }

        let mut summary = SyncSummary::default();
        let has_depot_data = holdings.as_ref().is_some_and(|holdings| !holdings.positions.is_empty())
            || security_movements.as_ref().is_some_and(|movements| !movements.entries.is_empty());
        if has_depot_data && self.account(account_id).is_some_and(|a| a.account_type != AccountType::Depot) {
            summary.converted_to_depot = self.convert_to_depot(account_id);
            if !summary.converted_to_depot {
                summary.holdings = HoldingsUpdate::NotADepot;
            }
        }
        let is_depot = self.account(account_id).is_some_and(|a| a.account_type == AccountType::Depot);
        let mut depot_synced_to = None;
        if is_depot {
            if let Some(holdings) = holdings {
                (summary.holdings, summary.balance) = self.record_bank_holdings(account_id, holdings, fetched_on);
            }
            if let Some(SyncedMovements { to, entries, complete, .. }) = security_movements {
                let outcome = self.merge_security_movements(account_id, entries);
                summary.new_security_entries = outcome.inserted;
                summary.absorbed_security_entries = outcome.absorbed;
                summary.reversed_security_entries = outcome.reversed;
                summary.skipped_security_movements = outcome.skipped;
                depot_synced_to = complete.then_some(to);
            }
        }

        let mut synced_to = None;
        if let Some(SyncedTransactions { from, to, mut entries, complete }) = transactions.filter(|_| !is_depot) {
            if !complete {
                entries.retain(|entry| entry.status.is_booked());
            }
            for entry in &mut entries {
                entry.provenance.source = TransactionSource::BankSync { connection_id };
                entry.category_id = None;
                entry.transfer = None;
                entry.comment = None;
                entry.checkmark = false;
            }
            let outcome = self.merge_transactions(account_id, entries, complete.then_some(from));
            summary.new_transactions = outcome.inserted - outcome.successors;
            summary.updated_pending = outcome.successors;
            summary.duplicates = outcome.duplicates;
            summary.removed_pending = outcome.removed_pending;
            summary.kept_pending = outcome.kept_pending;
            synced_to = complete.then_some(to);
        }

        summary.balance = match booked_balance {
            // A depot's balance is its valuation.
            _ if is_depot => summary.balance,
            None => BalanceUpdate::NotReported,
            Some(balance) if balance.amount.currency() != currency => BalanceUpdate::CurrencyMismatch,
            Some(balance) => {
                // Dates after the fetch day are not believed (a bank may
                // name the next business day; bad data anything): the
                // balance is then as of the fetch, and a stored one doesn't
                // keep every later balance out.
                let date = balance.date.filter(|date| *date <= fetched_on).unwrap_or(fetched_on);
                let account = self.account_mut(account_id).ok_or(SyncError::UnknownAccount(account_id))?;
                if account.balance_date.is_some_and(|known| known <= fetched_on && known > date) {
                    BalanceUpdate::Outdated
                } else {
                    account.balance = balance.amount;
                    account.balance_date = Some(date);
                    account.available_balance = None;
                    BalanceUpdate::Updated
                }
            }
        };
        let current = summary.balance == BalanceUpdate::Updated || booked_balance.is_none();
        if let Some(available) = available_balance.filter(|b| b.amount.currency() == currency && current && !is_depot) {
            if let Some(account) = self.account_mut(account_id) {
                account.available_balance = Some(available.amount);
            }
        }

        if let Some(link) =
            self.account_links.iter_mut().find(|l| l.account_id == account_id && l.connection_id == connection_id)
        {
            link.last_sync = link.last_sync.max(Some(fetched_at));
            link.synced_through = link.synced_through.max(synced_to);
            link.depot_synced_through = link.depot_synced_through.max(depot_synced_to);
        }
        if let Some(connection) = self.bank_connection_mut(connection_id) {
            connection.last_sync = connection.last_sync.max(Some(fetched_at));
        }
        let reconciled = self.reconcile_payment_orders(account_id, fetched_at);
        summary.reconciled_payments = reconciled.matched.len();
        summary.payments_executed_despite = reconciled.executed_despite.len();
        self.match_depot_payments();
        Ok(summary)
    }

    /// The booking date of the oldest pending entry a bank sync stored for
    /// `account_id`: the next sync should reach back to it, so it gets
    /// replaced.
    pub fn oldest_synced_pending(&self, account_id: u64) -> Option<Date> {
        self.transactions
            .iter()
            .filter(|tx| tx.account_id == account_id && is_synced_pending(tx))
            .map(|tx| tx.booking_date)
            .min()
    }

    /// Merges `incoming` bookings (with their provenance source set) into
    /// `account_id`; see the module documentation. Pending entries from a
    /// bank sync dated `pending_window` or later are replaced; `None`
    /// replaces only those a booked entry of `incoming` supersedes. A
    /// stored pending entry that `incoming` still lists as pending (by its
    /// fingerprint) is never superseded by a booking of the same batch:
    /// the batch says it is still open.
    pub(crate) fn merge_transactions(
        &mut self,
        account_id: u64,
        mut incoming: Vec<Transaction>,
        pending_window: Option<Date>,
    ) -> MergeOutcome {
        prepare(&mut incoming, account_id);
        let mut outcome = MergeOutcome::default();
        let mut next_id = self.next_transaction_id();

        // Earlier pending entries that this batch replaces.
        let superseding = IncomingKeys::of(incoming.iter().filter(|tx| tx.status.is_booked()));
        let still_listed: HashSet<TransactionFingerprint> =
            incoming.iter().filter(|tx| !tx.status.is_booked()).filter_map(|tx| tx.provenance.fingerprint).collect();
        let is_listed = |tx: &Transaction| tx.provenance.fingerprint.is_some_and(|f| still_listed.contains(&f));
        let is_stale = |tx: &Transaction| {
            tx.account_id == account_id
                && is_synced_pending(tx)
                && (pending_window.is_some_and(|from| tx.booking_date >= from)
                    || (superseding.supersedes(tx) && !is_listed(tx)))
        };
        let (stale, kept): (Vec<Transaction>, Vec<Transaction>) =
            std::mem::take(&mut self.transactions).into_iter().partition(is_stale);
        self.transactions = kept;

        // What this account's data brought in before, wherever the user has
        // moved it since (and nothing other accounts' data brought in).
        let of_account = |tx: &&Transaction| match tx.provenance.origin_account_id {
            Some(origin) => origin == account_id,
            None => tx.account_id == account_id,
        };
        let dismissed = || self.dismissed_bookings.iter().filter(|d| d.account_id == account_id);
        let known = KnownKeys::of(self.transactions.iter().filter(of_account), dismissed());
        let mut cross_source = CrossSource::new(self.transactions.iter().filter(of_account), dismissed(), &incoming);
        let first_inserted = self.transactions.len();
        for mut tx in incoming {
            if known.contains(&tx) || cross_source.claim(&tx) {
                outcome.duplicates += 1;
                continue;
            }
            tx.id = next_id;
            self.mark_transaction_ids_used(next_id);
            next_id = next_id.saturating_add(1);
            self.transactions.push(tx);
            outcome.inserted += 1;
        }

        // Successors of the replaced pending entries first, then of the
        // other pending entries of the account, which only a booking that
        // clearly succeeds them replaces.
        let mut taken = vec![false; self.transactions.len() - first_inserted];
        let successors = find_successors(&stale, &self.transactions[first_inserted..], &mut taken, Replacement::Due);
        let remaining_pending: Vec<Transaction> = self.transactions[..first_inserted]
            .iter()
            .filter(|tx| tx.account_id == account_id && is_synced_pending(tx) && !is_listed(tx))
            .cloned()
            .collect();
        let succeeded = find_successors(
            &remaining_pending,
            &self.transactions[first_inserted..],
            &mut taken,
            Replacement::IfSucceeded,
        );

        let mut replaced_ids = HashSet::new();
        for (old, successor) in remaining_pending.iter().zip(succeeded) {
            if let Some(index) = successor {
                self.hand_over(old, first_inserted + index);
                replaced_ids.insert(old.id);
                outcome.successors += 1;
            }
        }
        for (old, successor) in stale.into_iter().zip(successors) {
            match successor {
                Some(index) => {
                    self.hand_over(&old, first_inserted + index);
                    outcome.successors += 1;
                }
                None if self.has_user_data(&old) => {
                    self.transactions.push(old);
                    outcome.kept_pending += 1;
                }
                None => outcome.removed_pending += 1,
            }
        }
        if !replaced_ids.is_empty() {
            self.transactions.retain(|tx| !replaced_ids.contains(&tx.id));
        }
        outcome
    }

    /// Moves what the user added to the replaced pending entry `old` onto
    /// the transaction at `index` that succeeds it.
    fn hand_over(&mut self, old: &Transaction, index: usize) {
        let new_id = self.transactions[index].id;
        take_over_user_data(&mut self.transactions[index], old);
        for attachment in &mut self.attachments {
            if attachment.transaction_id == Some(old.id) {
                attachment.transaction_id = Some(new_id);
            }
        }
        self.move_depot_payment(old.id, new_id);
    }

    /// Remembers the deleted transaction `tx` if it came from a bank or a
    /// file (see the module documentation); manual entries need nothing.
    pub(crate) fn dismiss(&mut self, tx: &Transaction) {
        if tx.provenance.source == TransactionSource::Manual
            || (tx.provenance.bank_ref.is_none() && tx.provenance.fingerprint.is_none())
        {
            return;
        }
        let account_id = tx.provenance.origin_account_id.unwrap_or(tx.account_id);
        self.dismissed_bookings.push(DismissedBooking {
            account_id,
            booking_date: tx.booking_date,
            amount: tx.amount,
            booked: tx.status.is_booked(),
            bank_ref: tx.provenance.bank_ref.clone(),
            fingerprint: tx.provenance.fingerprint,
            source: tx.provenance.source,
            cross_keys: cross_key_texts(tx),
        });
        let of_account = || self.dismissed_bookings.iter().enumerate().filter(|(_, d)| d.account_id == account_id);
        if of_account().count() > MAX_DISMISSED_PER_ACCOUNT {
            if let Some((oldest, _)) = of_account().min_by_key(|(_, d)| d.booking_date) {
                self.dismissed_bookings.remove(oldest);
            }
        }
    }

    /// Whether the user added anything to `tx`.
    fn has_user_data(&self, tx: &Transaction) -> bool {
        tx.category_id.is_some()
            || tx.transfer.is_some()
            || tx.comment.is_some()
            || tx.checkmark
            || self.attachments.iter().any(|attachment| attachment.transaction_id == Some(tx.id))
            || self.has_depot_decision(tx.id)
    }
}

/// Whether `tx` is a provisional pending entry: one from a bank sync or a
/// file (e.g. MT942), which later data replaces. Manual entries never are.
fn is_synced_pending(tx: &Transaction) -> bool {
    !tx.status.is_booked()
        && matches!(tx.provenance.source, TransactionSource::BankSync { .. } | TransactionSource::FileImport(_))
}

/// Where a transaction's bank reference comes from: references are only
/// comparable within one source.
fn reference_space(source: TransactionSource) -> Option<TransactionSource> {
    match source {
        TransactionSource::Manual => None,
        other => Some(other),
    }
}

/// A key under which a booking from one source may be recognised in
/// another: its date, its amount and something that identifies it further.
type CrossKey = (Date, Money, String);

/// How much a [`CrossKey`] says on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyStrength {
    /// Identifies the booking (end-to-end reference, long purpose) when no
    /// other booking on either side has the same key.
    Identifying,
    /// Names the counterparty only (IBAN, direct debit mandate): the same
    /// counterparty may be paid the same amount twice a day, so the key
    /// counts only where the booking is the only one of its date and
    /// amount on both sides.
    Supporting,
}

/// The keys under which a booking from one source may be recognised in
/// another (see the module documentation).
fn cross_source_keys(tx: &Transaction) -> Vec<(CrossKey, KeyStrength)> {
    keyed(tx.booking_date, tx.amount, cross_key_texts(tx))
}

/// The parts of a booking's [`CrossKey`]s after its date and amount, each
/// starting with its kind (`e2e:`, `txt:`, `iban:`, `mandate:`; see
/// [`key_strength`]). Kept with a [`DismissedBooking`].
fn cross_key_texts(tx: &Transaction) -> Vec<String> {
    let mut texts = Vec::with_capacity(4);
    let reference = tx
        .end_to_end_reference
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty() && !PLACEHOLDER_REFERENCES.iter().any(|p| r.eq_ignore_ascii_case(p)));
    if let Some(reference) = reference {
        texts.push(format!("e2e:{reference}"));
    }
    let text: String = tx.purpose.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    // Too short a text (e.g. "Miete") says too little to merge on.
    if text.chars().count() >= 12 {
        texts.push(format!("txt:{text}"));
    }
    let compact = |value: Option<&str>| -> Option<String> {
        let compact: String = value?.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_uppercase).collect();
        (!compact.is_empty()).then_some(compact)
    };
    if let Some(iban) = compact(tx.counterparty_iban.as_deref()) {
        texts.push(format!("iban:{iban}"));
    }
    if let (Some(creditor), Some(mandate)) =
        (compact(tx.creditor_id.as_deref()), compact(tx.mandate_reference.as_deref()))
    {
        texts.push(format!("mandate:{creditor}/{mandate}"));
    }
    texts
}

/// How much a key text (see [`cross_key_texts`]) says: references and
/// texts identify, counterparty details only support.
fn key_strength(text: &str) -> KeyStrength {
    if text.starts_with("iban:") || text.starts_with("mandate:") {
        KeyStrength::Supporting
    } else {
        KeyStrength::Identifying
    }
}

fn keyed(booking_date: Date, amount: Money, texts: Vec<String>) -> Vec<(CrossKey, KeyStrength)> {
    texts
        .into_iter()
        .map(|text| {
            let strength = key_strength(&text);
            ((booking_date, amount, text), strength)
        })
        .collect()
}

/// A booking that a booked entry from another source may turn out to be:
/// a stored one, or one the user deleted.
struct CrossCandidate<'a> {
    referenced: ReferencedBooking,
    fingerprint: Option<TransactionFingerprint>,
    bank_ref: Option<&'a str>,
    space: Option<TransactionSource>,
    keys: Vec<(CrossKey, KeyStrength)>,
}

impl<'a> CrossCandidate<'a> {
    fn stored(tx: &'a Transaction) -> Self {
        Self {
            referenced: ReferencedBooking::of(tx),
            fingerprint: tx.provenance.fingerprint,
            bank_ref: tx.provenance.bank_ref.as_deref(),
            space: reference_space(tx.provenance.source),
            keys: cross_source_keys(tx),
        }
    }

    fn dismissed(booking: &'a DismissedBooking) -> Self {
        Self {
            referenced: ReferencedBooking::of_dismissed(booking),
            fingerprint: booking.fingerprint,
            bank_ref: booking.bank_ref.as_deref(),
            space: reference_space(booking.source),
            keys: keyed(booking.booking_date, booking.amount, booking.cross_keys.clone()),
        }
    }
}

/// Recognises booked entries from another source, see the module
/// documentation. Conservative: a key only counts when both sides have it
/// exactly once.
struct CrossSource {
    /// Key → indices into `stored` of booked transactions with that key.
    stored_keys: HashMap<CrossKey, Vec<usize>>,
    /// Source of each stored candidate, and whether it was claimed.
    stored: Vec<(Option<TransactionSource>, bool)>,
    /// How often each key occurs among the batch's booked entries.
    incoming_keys: HashMap<CrossKey, usize>,
    /// How many stored bookings (of any source) have each date and amount.
    stored_bookings: HashMap<(Date, Money), usize>,
    /// How many of the batch's booked entries have each date and amount.
    incoming_bookings: HashMap<(Date, Money), usize>,
}

impl CrossSource {
    /// `stored` and `dismissed` are this account's stored transactions and
    /// the bookings deleted from it; only booked ones count.
    fn new<'a>(
        stored: impl Iterator<Item = &'a Transaction>,
        dismissed: impl Iterator<Item = &'a DismissedBooking>,
        incoming: &[Transaction],
    ) -> Self {
        // Stored bookings an entry of the batch recognises by its own keys
        // (as `KnownKeys` does) are taken: they still count when judging
        // whether a key is unique, but can't absorb another entry.
        let mut incoming_refs: HashMap<&str, Vec<&Transaction>> = HashMap::new();
        for tx in incoming {
            if let Some(bank_ref) = tx.provenance.bank_ref.as_deref() {
                incoming_refs.entry(bank_ref).or_default().push(tx);
            }
        }
        let fingerprints = |unreferenced_only: bool| -> HashSet<TransactionFingerprint> {
            incoming
                .iter()
                .filter(|tx| !unreferenced_only || tx.provenance.bank_ref.is_none())
                .filter_map(|tx| tx.provenance.fingerprint)
                .collect()
        };
        let (all_fingerprints, unreferenced_fingerprints) = (fingerprints(false), fingerprints(true));
        let mut cross = Self {
            stored_keys: HashMap::new(),
            stored: Vec::new(),
            incoming_keys: HashMap::new(),
            stored_bookings: HashMap::new(),
            incoming_bookings: HashMap::new(),
        };
        let candidates = stored
            .filter(|tx| tx.status.is_booked())
            .map(CrossCandidate::stored)
            .chain(dismissed.filter(|booking| booking.booked).map(CrossCandidate::dismissed));
        for candidate in candidates {
            let referenced = &candidate.referenced;
            *cross.stored_bookings.entry((referenced.booking_date, referenced.amount)).or_default() += 1;
            let Some(fingerprint) = candidate.fingerprint else {
                continue;
            };
            let Some(space) = candidate.space else {
                continue;
            };
            let taken = match candidate.bank_ref {
                // A reused reference alone doesn't take it (see `KnownKeys`).
                Some(bank_ref) => {
                    incoming_refs.get(bank_ref).is_some_and(|txs| txs.iter().any(|t| referenced.is(t)))
                        || unreferenced_fingerprints.contains(&fingerprint)
                }
                None => all_fingerprints.contains(&fingerprint),
            };
            let index = cross.stored.len();
            cross.stored.push((Some(space), taken));
            for (key, _) in candidate.keys {
                cross.stored_keys.entry(key).or_default().push(index);
            }
        }
        for tx in incoming.iter().filter(|tx| tx.status.is_booked()) {
            *cross.incoming_bookings.entry((tx.booking_date, tx.amount)).or_default() += 1;
            for (key, _) in cross_source_keys(tx) {
                *cross.incoming_keys.entry(key).or_default() += 1;
            }
        }
        cross
    }

    /// Whether `tx` is a stored booking from another source; claims it.
    fn claim(&mut self, tx: &Transaction) -> bool {
        if !tx.status.is_booked() {
            return false;
        }
        let space = reference_space(tx.provenance.source);
        let day_and_amount = (tx.booking_date, tx.amount);
        let only_booking_of_its_kind = self.stored_bookings.get(&day_and_amount) == Some(&1)
            && self.incoming_bookings.get(&day_and_amount) == Some(&1);
        for (key, strength) in cross_source_keys(tx) {
            if strength == KeyStrength::Supporting && !only_booking_of_its_kind {
                continue;
            }
            if self.incoming_keys.get(&key) != Some(&1) {
                continue;
            }
            let Some([index]) = self.stored_keys.get(&key).map(Vec::as_slice) else {
                continue;
            };
            let (stored_space, claimed) = &mut self.stored[*index];
            if !*claimed && *stored_space != space {
                *claimed = true;
                return true;
            }
        }
        false
    }
}

/// Readies a batch for merging: assigns it to the account, drops bank
/// references that can't identify a booking (placeholders, and references
/// the batch uses more than once), and numbers the fingerprints — booked
/// entries first, then pending ones, so pending entries coming and going
/// never shift the occurrence indices of booked ones, and a pending entry
/// never takes the index of an identical booked one.
fn prepare(batch: &mut [Transaction], account_id: u64) {
    let mut uses: HashMap<String, usize> = HashMap::new();
    for tx in batch.iter_mut() {
        tx.id = 0;
        tx.account_id = account_id;
        tx.provenance.origin_account_id = Some(account_id);
        tx.provenance.bank_ref = tx
            .provenance
            .bank_ref
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty() && !PLACEHOLDER_REFERENCES.iter().any(|p| r.eq_ignore_ascii_case(p)))
            .map(str::to_owned);
        if let Some(bank_ref) = &tx.provenance.bank_ref {
            *uses.entry(bank_ref.clone()).or_default() += 1;
        }
    }
    let mut counter = OccurrenceCounter::default();
    for booked in [true, false] {
        for tx in batch.iter_mut().filter(|tx| tx.status.is_booked() == booked) {
            if tx.provenance.bank_ref.as_ref().is_some_and(|r| uses.get(r).copied().unwrap_or(0) > 1) {
                tx.provenance.bank_ref = None;
            }
            tx.provenance.fingerprint = Some(counter.next(tx.fingerprint_key()));
        }
    }
}

/// Duplicate-detection keys of the stored transactions of one account, and
/// of the bookings the user deleted from it.
struct KnownKeys {
    stored: Keys,
    dismissed_booked: Keys,
    dismissed_pending: Keys,
}

impl KnownKeys {
    fn of<'a>(
        stored: impl Iterator<Item = &'a Transaction>,
        dismissed: impl Iterator<Item = &'a DismissedBooking>,
    ) -> Self {
        let mut keys =
            Self { stored: Keys::default(), dismissed_booked: Keys::default(), dismissed_pending: Keys::default() };
        for tx in stored {
            keys.stored.add(tx.provenance.bank_ref.as_deref(), ReferencedBooking::of(tx), tx.provenance.fingerprint);
        }
        for booking in dismissed {
            let referenced = ReferencedBooking::of_dismissed(booking);
            let keys = if booking.booked { &mut keys.dismissed_booked } else { &mut keys.dismissed_pending };
            keys.add(booking.bank_ref.as_deref(), referenced, booking.fingerprint);
        }
        keys
    }

    /// Whether `tx` is stored already, or a deleted entry of its status.
    fn contains(&self, tx: &Transaction) -> bool {
        let dismissed = if tx.status.is_booked() { &self.dismissed_booked } else { &self.dismissed_pending };
        self.stored.contains(tx) || dismissed.contains(tx)
    }
}

/// The keys of a set of bookings.
#[derive(Default)]
struct Keys {
    /// What each bank reference referred to.
    bank_refs: HashMap<String, Vec<ReferencedBooking>>,
    /// Fingerprints of every booking.
    fingerprints: HashSet<TransactionFingerprint>,
    /// Fingerprints of bookings without a bank reference.
    unreferenced: HashSet<TransactionFingerprint>,
}

impl Keys {
    fn add(
        &mut self,
        bank_ref: Option<&str>,
        referenced: ReferencedBooking,
        fingerprint: Option<TransactionFingerprint>,
    ) {
        match bank_ref {
            Some(bank_ref) => self.bank_refs.entry(bank_ref.to_owned()).or_default().push(referenced),
            None => self.unreferenced.extend(fingerprint),
        }
        self.fingerprints.extend(fingerprint);
    }

    /// Whether `tx` is one of these bookings: by its bank reference if a
    /// booking with it is the same booking, or else by its fingerprint —
    /// among all bookings if it has no reference, among those without one
    /// if its reference is unknown or refers to another booking (the same
    /// booking from a source that had no reference for it).
    fn contains(&self, tx: &Transaction) -> bool {
        let fingerprint = tx.provenance.fingerprint;
        match &tx.provenance.bank_ref {
            Some(bank_ref) => {
                self.bank_refs.get(bank_ref.as_str()).is_some_and(|stored| stored.iter().any(|b| b.is(tx)))
                    || fingerprint.is_some_and(|f| self.unreferenced.contains(&f))
            }
            None => fingerprint.is_some_and(|f| self.fingerprints.contains(&f)),
        }
    }
}

/// What a stored transaction's bank reference referred to.
struct ReferencedBooking {
    booking_date: Date,
    amount: Money,
    /// The content the transaction arrived with (see `fingerprint`), even
    /// if the user has edited it since.
    original: Option<FingerprintKey>,
}

impl ReferencedBooking {
    fn of(tx: &Transaction) -> Self {
        Self { booking_date: tx.booking_date, amount: tx.amount, original: tx.provenance.fingerprint.map(|f| f.key) }
    }

    fn of_dismissed(booking: &DismissedBooking) -> Self {
        Self {
            booking_date: booking.booking_date,
            amount: booking.amount,
            original: booking.fingerprint.map(|f| f.key),
        }
    }

    /// Whether `incoming`, which has the same reference, is this booking:
    /// it has the same date and amount (the bank may correct the text), or
    /// the content this booking originally had (the user may have edited
    /// its date or amount).
    fn is(&self, incoming: &Transaction) -> bool {
        (self.booking_date == incoming.booking_date && self.amount == incoming.amount)
            || self.original.is_some_and(|key| incoming.provenance.fingerprint.is_some_and(|f| f.key == key))
    }
}

/// Keys of the booked entries of a batch, which supersede stored pending
/// entries with the same key wherever those are dated: the same
/// fingerprint, or the same bank reference on a booking at most
/// [`MAX_PENDING_SHIFT_DAYS`] away (references are reused, and the amount
/// may change when an entry is booked).
struct IncomingKeys<'a> {
    /// The booking dates of the entries with each bank reference.
    bank_refs: HashMap<&'a str, Vec<Date>>,
    fingerprints: HashSet<TransactionFingerprint>,
}

impl<'a> IncomingKeys<'a> {
    fn of(booked: impl Iterator<Item = &'a Transaction>) -> Self {
        let mut keys = Self { bank_refs: HashMap::new(), fingerprints: HashSet::new() };
        for tx in booked {
            if let Some(bank_ref) = tx.provenance.bank_ref.as_deref() {
                keys.bank_refs.entry(bank_ref).or_default().push(tx.booking_date);
            }
            keys.fingerprints.extend(tx.provenance.fingerprint);
        }
        keys
    }

    fn supersedes(&self, pending: &Transaction) -> bool {
        let nearby = |date: &Date| pending.booking_date.days_until(*date).abs() <= MAX_PENDING_SHIFT_DAYS;
        pending.provenance.bank_ref.as_deref().and_then(|r| self.bank_refs.get(r)).is_some_and(|d| d.iter().any(nearby))
            || pending.provenance.fingerprint.is_some_and(|f| self.fingerprints.contains(&f))
    }
}

/// Whether pending entries are being replaced anyway, or only if a booking
/// clearly succeeds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replacement {
    /// The batch replaces them (see `merge_transactions`): any recognisable
    /// successor, pending or booked, takes over their user data.
    Due,
    /// They stay unless a new *booking* succeeds them by one of the certain
    /// criteria (not the counterparty alone).
    IfSucceeded,
}

/// For each pending entry, the index (into `inserted`) of the new entry that
/// succeeds it, if one is recognisable; `taken` marks the new entries that
/// already succeed one, and each succeeds at most one. Tried from the most
/// to the least certain criterion, each over all entries before the next:
/// the same bank reference within [`MAX_PENDING_SHIFT_DAYS`]; the same
/// end-to-end reference and amount; the same content; the same amount and
/// counterparty within [`MAX_PENDING_SHIFT_DAYS`] (for
/// [`Replacement::IfSucceeded`] only a booking not dated before the pending
/// entry); and, only for [`Replacement::Due`], the same counterparty within
/// that time if it is the only candidate (card payments are often booked with a different
/// amount, e.g. a tip).
fn find_successors(
    stale: &[Transaction],
    inserted: &[Transaction],
    taken: &mut [bool],
    replacement: Replacement,
) -> Vec<Option<usize>> {
    type Criterion = fn(&Transaction, &Transaction) -> bool;
    let same_ref: Criterion = |old, new| {
        old.provenance.bank_ref.is_some()
            && old.provenance.bank_ref == new.provenance.bank_ref
            && old.booking_date.days_until(new.booking_date).abs() <= MAX_PENDING_SHIFT_DAYS
    };
    let same_end_to_end: Criterion = |old, new| {
        old.amount == new.amount
            && old.end_to_end_reference.as_deref().is_some_and(|r| {
                !PLACEHOLDER_REFERENCES.iter().any(|p| r.eq_ignore_ascii_case(p))
                    && new.end_to_end_reference.as_deref() == Some(r)
            })
    };
    let same_content: Criterion = |old, new| {
        old.provenance.fingerprint.map(|f| f.key) == new.provenance.fingerprint.map(|f| f.key)
            && old.provenance.fingerprint.is_some()
    };
    let same_amount_and_party: Criterion = |old, new| old.amount == new.amount && same_party_nearby(old, new);
    let criteria: [(Criterion, bool); 5] = [
        (same_ref, false),
        (same_end_to_end, false),
        (same_content, false),
        (same_amount_and_party, false),
        (|old, new| old.amount.currency() == new.amount.currency() && same_party_nearby(old, new), true),
    ];

    // A pending entry that stays unless succeeded may still be pending: a
    // booking of the same amount and counterparty dated before it is an
    // earlier purchase (the same coffee twice a week), not its booking.
    let booked_later_same_amount_and_party: Criterion =
        |old, new| new.booking_date >= old.booking_date && old.amount == new.amount && same_party_nearby(old, new);
    let usable = match replacement {
        Replacement::Due => criteria.to_vec(),
        Replacement::IfSucceeded => {
            vec![criteria[0], criteria[1], criteria[2], (booked_later_same_amount_and_party, false)]
        }
    };
    let mut result = vec![None; stale.len()];
    for (criterion, must_be_unique) in usable {
        for (old, slot) in stale.iter().zip(result.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            let mut candidates = inserted.iter().enumerate().filter(|(i, new)| {
                !taken[*i] && (replacement == Replacement::Due || new.status.is_booked()) && criterion(old, new)
            });
            let first = candidates.next().map(|(i, _)| i);
            if must_be_unique && candidates.next().is_some() {
                continue;
            }
            if let Some(index) = first {
                taken[index] = true;
                *slot = Some(index);
            }
        }
    }
    result
}

/// Same (non-empty) counterparty, ignoring case and spacing, and dates at
/// most [`MAX_PENDING_SHIFT_DAYS`] apart.
fn same_party_nearby(old: &Transaction, new: &Transaction) -> bool {
    let party = |tx: &Transaction| tx.counterparty.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let old_party = party(old);
    !old_party.is_empty()
        && old_party == party(new)
        && old.booking_date.days_until(new.booking_date).abs() <= MAX_PENDING_SHIFT_DAYS
}

/// Copies what the user added to a replaced pending entry onto its
/// successor (new entries have none of their own).
fn take_over_user_data(successor: &mut Transaction, old: &Transaction) {
    successor.category_id = successor.category_id.or(old.category_id);
    successor.transfer = successor.transfer.or(old.transfer);
    if successor.comment.is_none() {
        successor.comment.clone_from(&old.comment);
    }
    successor.checkmark |= old.checkmark;
}

#[cfg(test)]
mod tests;
