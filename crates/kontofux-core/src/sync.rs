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
// - Some banks name pending entries only in a list of their own. One from
//   there isn't gone because a statement names none, and none is gone because
//   that list didn't come (`pending`).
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

//
// - A stored transaction that exactly one entry of the batch is learns what
//   it lacks from it (`complete`): what the bank says beyond the fields
//   (`Transaction::extras`), and fields that are only shown. What it has
//   stays, and what the user can edit, a rule reads or a booking is
//   recognised by isn't filled.
// - Kontofux up to 0.0.2 read some texts differently; `earlier` recognises
//   the bookings those versions stored.
// - An account another source kept up to date until the link's
//   `source_start` (one source per account, `crate::bank_link::switch`):
//   the new link's syncs leave out what is dated before the days the two
//   overlap, and match the booked entries of those days that the rules
//   above don't recognise against the account's bookings from other
//   sources, one to one by amount and date (`overlap`). What such an entry
//   was taken for is noted on the booking (`also_reported`), so that it is
//   recognised in every later sync, whatever its range and whatever other
//   entries come.
// - The same goes for every other sync of an account with bookings from
//   statement files, with those bookings: a file came first, the bank
//   second. Where the account was linked anew instead of switched, those of
//   its earlier connections are compared, too, but only mark. An account
//   without any is synced by the rules above alone.
// - One source may report a booking of several payments as its total, another
//   each payment. Where the payments of one booking add up to the other
//   source's total, a sync and an import mark what comes second (`batches`).

mod also_reported;
pub(crate) mod batches;
mod complete;
mod earlier;
mod overlap;
mod pending;
mod recognise;
mod statements;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

pub use also_reported::{also_reported, AlsoReportedAs};
pub use batches::PossibleDuplicateOf;
use complete::{completed, inherit};
pub(crate) use earlier::mark as mark_read_earlier;
use earlier::EarlierReading;
pub(crate) use overlap::Overlap;
use overlap::{Others, Verdict};
use recognise::{cross_key_texts, recognise, Bookings, Entry, Recognised};
pub(crate) use statements::ReadFrom;
pub use statements::{BankStatement, MAX_STATEMENTS_PER_ACCOUNT};

use crate::depot::merge::{HoldingsUpdate, SyncHoldings, SyncedMovements};
use crate::extras::{keys, Flag, Key, Scope};
use crate::fingerprint::{OccurrenceCounter, TransactionFingerprint};
use crate::import::duplicates::{
    self, same_party, BookingKey, DuplicateDecision, FileEntries, PossibleCheck, PossibleDuplicate,
};
use crate::POSSIBLE_DUPLICATE_DAYS;
use crate::{
    AccountType, BankExtras, BookingStatus, Database, Date, DismissedBooking, Money, PendingListFailure, PendingReport,
    Timestamp, Transaction, TransactionSource,
};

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
    /// What is known of the pending entries, which a bank may name in a list
    /// of its own.
    pub pending: PendingReport,
    /// How asking for that list failed, if it did.
    pub pending_list_failure: Option<PendingListFailure>,
    /// Whether the bank sent entries for the range that couldn't be read or
    /// used. They are missing in `entries`, so none of these is sure to be the
    /// only one that may be a booking from elsewhere.
    pub unreadable: bool,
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
    /// What else the bank said with the booked balance: the account's
    /// `extras`, as far as they are the bank's.
    pub balance_details: BankExtras,
    /// What the statements the transactions come from say beyond them, in
    /// the bank's order.
    pub statements: Vec<BankStatement>,
    /// The transactions, if they were fetched (ignored for a depot).
    pub transactions: Option<SyncedTransactions>,
    /// A depot's statement of holdings, if fetched.
    pub holdings: Option<SyncHoldings>,
    /// A depot's movements, if fetched.
    pub security_movements: Option<SyncedMovements>,
    /// Whether the bank asks for a TAN each time it sends a depot's
    /// movements; `None` if none were wanted.
    pub movements_need_tan: Option<bool>,
}

/// What the first sync of a link that took its account over from another
/// source left out (see [`SyncSummary::switch_left_out`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchLeftOut {
    /// The first day it keeps bookings from.
    pub first_day: Date,
    /// Left out entries the account has a booking of from another source
    /// (the same amount at most [`POSSIBLE_DUPLICATE_DAYS`] days away).
    pub known: usize,
    /// The other left out entries: the earlier source never had them.
    pub other: usize,
}

/// An entry of the bank's that was left out as a booking the account has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOutEntry {
    pub day: Date,
    pub amount: Money,
    /// In the bank's words; may be empty.
    pub counterparty: String,
}

/// The entries a sync took for bookings the account has from another source,
/// and left out (see [`SyncSummary::matched_elsewhere`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchedElsewhere {
    pub count: usize,
    /// At most [`Self::MOST_NAMED`] of them: first the ones without a
    /// counterparty to compare (on either side), which only the amount and
    /// the day say are the same; each newest first.
    pub first: Vec<LeftOutEntry>,
}

impl MatchedElsewhere {
    pub const MOST_NAMED: usize = 3;

    /// Of the entries left out, each with the booking it was taken for.
    fn of<'a>(entries: impl Iterator<Item = (&'a Transaction, &'a Transaction)>) -> Self {
        let mut entries: Vec<(bool, &Transaction)> =
            entries.map(|(entry, booking)| (same_party(entry, booking).is_some(), entry)).collect();
        entries.sort_by_key(|(compared, tx)| (*compared, std::cmp::Reverse(tx.booking_date)));
        let named = entries.iter().take(Self::MOST_NAMED).map(|(_, tx)| LeftOutEntry {
            day: tx.booking_date,
            amount: tx.amount,
            counterparty: tx.counterparty.trim().to_owned(),
        });
        Self { count: entries.len(), first: named.collect() }
    }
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSummary {
    /// Entries not seen before (booked or pending).
    pub new_transactions: usize,
    /// Entries that succeed an earlier pending entry: it was booked, or is
    /// still pending.
    pub updated_pending: usize,
    /// Entries already stored (or deleted by the user) and therefore
    /// skipped.
    pub duplicates: usize,
    /// Of the stored transactions among them, those that learned something
    /// the bank says about them.
    pub completed: usize,
    /// Earlier pending entries the bank no longer reports, removed.
    pub removed_pending: usize,
    /// Earlier pending entries the bank no longer reports, kept because
    /// the user changed them.
    pub kept_pending: usize,
    /// The bank wants a TAN for its list of pending transactions, so it wasn't
    /// asked for it: said when it is first noticed, not with every sync.
    pub pending_list_needs_tan: bool,
    pub balance: BalanceUpdate,
    /// Sent payment orders whose booking arrived with this batch.
    pub reconciled_payments: usize,
    /// Of those, orders that were recorded as not executed: the booking
    /// shows they were (see [`crate::PaymentOrder::executed_despite`]).
    pub payments_executed_despite: usize,
    /// Entries dated before the days this connection keeps the account's
    /// bookings from, left out: an earlier source kept it up to date then
    /// ([`Database::keeps_bookings_from`]).
    pub left_out_before_source: usize,
    /// On the first sync of a link that took its account over: what it left
    /// out, to be said once; nothing if that is only of the days it reads
    /// to compare them ([`Database::reads_bookings_from`]).
    pub switch_left_out: Option<SwitchLeftOut>,
    /// Of [`Self::duplicates`], the entries this sync took for a booking the
    /// account has from another source by its amount, its day and its
    /// counterparty alone, and left out (`crate::sync::overlap`). Later syncs
    /// know them; the booking says it ([`also_reported`]).
    pub matched_elsewhere: MatchedElsewhere,
    /// Of the new entries, those that may be bookings the account has from
    /// another source (from its earlier one, around the day this connection
    /// took it over, or from a file): stored and marked
    /// (`keys::POSSIBLE_DUPLICATE`). Only those this sync marked: not one that
    /// succeeds an entry marked before (a pending entry listed again, or
    /// booked).
    pub possible_duplicates: usize,
    /// Entries (booked or pending) in another currency than the account's,
    /// left out: an account holds one currency, and an amount is never
    /// converted.
    pub other_currency: usize,
    /// A depot's movements not seen before, stored as entries.
    pub new_security_entries: usize,
    /// Of the depot's movements, those that took the place of an entry the
    /// user had made for them.
    pub absorbed_security_entries: usize,
    /// Of the depot's entries, those the bank reversed.
    pub reversed_security_entries: usize,
    /// Of the depot's movements, those that couldn't be used.
    pub skipped_security_movements: usize,
    /// Of the depot's entries, those that learned something the bank says
    /// about them.
    pub completed_security_entries: usize,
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

/// Where the bookings [`Database::merge_transactions`] merges come from.
pub(crate) enum Merge<'a, 'b> {
    /// A bank sync. A stored transaction an import brought in that an entry
    /// turns out to be stands for the bank's booking from now on
    /// ([`crate::ImportedIn::reported_by_bank`]).
    Sync,
    /// A bank sync whose entries are compared with the account's bookings
    /// from other sources (`overlap`), like [`Self::Sync`].
    SourceOverlap(Overlap),
    /// A statement file: entries that may be bookings of another source are
    /// paired with them and imported as the user decided
    /// (`crate::import::duplicates`).
    Import(&'a mut PossibleCheck<'b>),
}

/// The result of merging a batch of bookings into an account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MergeOutcome {
    pub(crate) inserted: usize,
    pub(crate) successors: usize,
    pub(crate) duplicates: usize,
    /// Of `duplicates`, those a source overlap matched.
    pub(crate) matched: MatchedElsewhere,
    pub(crate) completed: usize,
    pub(crate) removed_pending: usize,
    pub(crate) kept_pending: usize,
    /// Inserted entries newly marked as possible duplicates in a source
    /// overlap or for their batch; those of an import's check not among them.
    pub(crate) flagged: usize,
}

impl Database {
    /// Applies what a bank sync fetched for one account: new transactions
    /// (see the module documentation for duplicates and pending entries),
    /// the bank's balances, and the account's sync progress.
    ///
    /// The bank's booked balance becomes the account's balance (with its
    /// date) unless it is in another currency or older than the balance
    /// the account already has; the available balance is stored along with
    /// it, and what else the bank said with it replaces what it said before.
    /// What the statements say beyond their transactions is kept
    /// (`sync/statements.rs`). The link's and connection's last sync time is updated: only call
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
            balance_details,
            statements,
            transactions,
            holdings,
            security_movements,
            movements_need_tan,
        } = batch;
        let currency = self.account(account_id).ok_or(SyncError::UnknownAccount(account_id))?.currency();
        let Some(link) =
            self.account_links.iter().find(|l| l.account_id == account_id && l.connection_id == connection_id)
        else {
            return Err(SyncError::NotLinked { account_id, connection_id });
        };
        // An earlier source's days (see `overlap`), as the link stood
        // before this batch.
        let keeps_from = self.keeps_bookings_from(link);
        let reads_from = self.reads_bookings_from(link);
        let overlap_start = link.source_start.filter(|_| self.in_source_overlap(link));
        let switched = link.source_start.is_some();
        let first_after_switch = switched && link.synced_through.is_none();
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
            if let Some(SyncedMovements { to, entries, complete, mut statements, .. }) = security_movements {
                let (outcome, uncounted) = self.merge_security_movements(account_id, &entries);
                summary.new_security_entries = outcome.inserted;
                summary.absorbed_security_entries = outcome.absorbed;
                summary.reversed_security_entries = outcome.reversed;
                summary.skipped_security_movements = outcome.skipped;
                summary.completed_security_entries = outcome.completed;
                depot_synced_to = complete.then_some(to);
                if !uncounted.is_empty() {
                    // With one read they are the pages of one statement.
                    let mut last = statements.pop().unwrap_or_default();
                    last.extras = uncounted.added_to(&last.extras, keys::UNCOUNTED_MOVEMENTS);
                    statements.push(last);
                }
                self.record_statements(account_id, statements, ReadFrom::Bank, fetched_on);
            }
            if let Some(needed) = movements_need_tan {
                self.note(account_id, keys::MOVEMENTS_NEED_TAN, needed);
            }
        }

        let mut synced_to = None;
        if let Some(SyncedTransactions { from, to, mut entries, complete, pending, pending_list_failure, unreadable }) =
            transactions.filter(|_| !is_depot)
        {
            self.note_pending_list(account_id, connection_id, pending, pending_list_failure, fetched_on);
            match pending {
                PendingReport::NeedsTan => {
                    summary.pending_list_needs_tan = self.note(account_id, keys::PENDING_LIST_NEEDS_TAN, true);
                }
                PendingReport::Listed => _ = self.note(account_id, keys::PENDING_LIST_NEEDS_TAN, false),
                PendingReport::WithBooked | PendingReport::Unknown => {}
            }
            let source = TransactionSource::BankSync { connection_id };
            let replaces = pending::Replaces {
                source,
                report: pending,
                complete,
                names_some: entries.iter().any(|entry| entry.status == BookingStatus::Pending),
                from: keeps_from.map_or(from, |first| from.max(first)),
                source_from: keeps_from.unwrap_or(Date::MIN),
                today: fetched_on,
            };
            entries.retain(|entry| match entry.status {
                BookingStatus::Booked => true,
                BookingStatus::Pending => complete && pending::names_pending(pending),
                BookingStatus::Future => complete,
            });
            let before = entries.len();
            entries.retain(|entry| entry.amount.currency() == currency);
            summary.other_currency = before - entries.len();
            if summary.other_currency > 0 {
                log::warn!(
                    "{} entries of a sync were in another currency than their account's and were left out",
                    summary.other_currency
                );
            }
            if pending == PendingReport::Listed {
                pending::leave_out_booked(&mut entries);
                pending::mark_listed(&mut entries);
            }
            let mut left_out = Vec::new();
            if let Some(first) = keeps_from {
                let (kept, out): (Vec<Transaction>, Vec<Transaction>) =
                    entries.into_iter().partition(|entry| entry.booking_date >= first);
                entries = kept;
                summary.left_out_before_source = out.len();
                // If they are only of the days read to compare, nobody asked
                // for them.
                let older = out.iter().any(|tx| reads_from.is_some_and(|reads| tx.booking_date < reads));
                if first_after_switch && older {
                    let known = out.iter().filter(|tx| self.has_booking_near(account_id, source, tx)).count();
                    summary.switch_left_out = Some(SwitchLeftOut { first_day: first, known, other: out.len() - known });
                }
                left_out = out.iter().filter(|tx| tx.status.is_booked()).map(BookingKey::of).collect();
            }
            let (first, start, others) = match overlap_start {
                Some(start) => (start.add_days(-crate::SOURCE_OVERLAP_DAYS), start, Others::EarlierSource),
                // After a switch the days of the earlier connection are over.
                None if switched => (Date::MIN, Date::MIN, Others::Files),
                None => (Date::MIN, Date::MIN, Others::FilesAndConnections),
            };
            let overlap = Overlap {
                account_id,
                from: first,
                start,
                source,
                // An entry that couldn't be read may be any booking.
                range: (complete && !unreadable).then_some((from, to)),
                left_out,
                others,
            };
            for entry in &mut entries {
                entry.provenance.source = source;
                entry.provenance.import_batch = None;
                entry.category_id = None;
                entry.transfer = None;
                entry.comment = None;
                entry.checkmark = false;
            }
            // An account with nothing to compare is synced as if this didn't
            // exist.
            let merge = match self.has_bookings_to_compare(account_id, &overlap) {
                true => Merge::SourceOverlap(overlap),
                false => Merge::Sync,
            };
            let outcome = self.merge_transactions(account_id, entries, Some(&replaces), merge);
            summary.new_transactions = outcome.inserted - outcome.successors;
            summary.possible_duplicates = outcome.flagged;
            summary.matched_elsewhere = outcome.matched;
            summary.updated_pending = outcome.successors;
            summary.duplicates = outcome.duplicates;
            summary.completed = outcome.completed;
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
                    account.extras = account.extras.updated(Scope::Account, &balance_details);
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

        self.record_statements(account_id, statements, ReadFrom::Bank, fetched_on);

        if let Some(link) =
            self.account_links.iter_mut().find(|l| l.account_id == account_id && l.connection_id == connection_id)
        {
            link.last_sync = link.last_sync.max(Some(fetched_at));
            link.synced_through = link.synced_through.max(synced_to);
            link.depot_synced_through = link.depot_synced_through.max(depot_synced_to);
            link.backfill_due &= synced_to.or(depot_synced_to).is_none();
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

    /// Whether the account has a booking its syncs are compared with.
    fn has_bookings_to_compare(&self, account_id: u64, overlap: &Overlap) -> bool {
        self.bookings_to_compare(account_id).stored.iter().any(|(_, tx)| overlap.compares(tx))
    }

    /// Whether the account has a booked transaction from another source than
    /// `source` (not one entered by hand) of `tx`'s amount at most
    /// [`POSSIBLE_DUPLICATE_DAYS`] days from it.
    fn has_booking_near(&self, account_id: u64, source: TransactionSource, tx: &Transaction) -> bool {
        self.transactions.iter().any(|stored| {
            stored.provenance.origin_account_id.unwrap_or(stored.account_id) == account_id
                && stored.status.is_booked()
                && stored.provenance.source != source
                && stored.provenance.source != TransactionSource::Manual
                && stored.amount == tx.amount
                && stored.booking_date.days_until(tx.booking_date).abs() <= POSSIBLE_DUPLICATE_DAYS
        })
    }

    /// Keeps `applies` as the app's note `key` on the account; whether that is
    /// news.
    fn note(&mut self, account_id: u64, key: Key<Flag>, applies: bool) -> bool {
        let Some(account) = self.account_mut(account_id).filter(|account| account.extras.has(key) != applies) else {
            return false;
        };
        let mut extras = account.extras.edit();
        match applies {
            true => _ = extras.mark(key, true),
            false => extras.remove(key.number()),
        }
        account.extras = extras.build();
        true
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
    /// `account_id`; see the module documentation. Pending entries that
    /// `replaces` covers are replaced; `None` replaces only those a booked
    /// entry of `incoming` supersedes. A
    /// stored pending entry that `incoming` still lists as pending (by its
    /// fingerprint) is never superseded by a booking of the same batch:
    /// the batch says it is still open. `merge` says where they come from.
    pub(crate) fn merge_transactions(
        &mut self,
        account_id: u64,
        mut incoming: Vec<Transaction>,
        replaces: Option<&pending::Replaces>,
        merge: Merge<'_, '_>,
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
                && (replaces.is_some_and(|replaces| replaces.covers(tx))
                    || (superseding.supersedes(tx) && !is_listed(tx)))
        };
        let stale = self.transactions.extract(is_stale);

        let account = self.account(account_id).cloned();
        let earlier = account.as_ref().and_then(EarlierReading::of);
        let bookings = self.bookings_of(account_id);
        let Recognised { entries, stored: recognised } = recognise(&bookings, &incoming, earlier.as_ref());
        let (mut check, overlap) = match merge {
            Merge::Import(check) => (Some(check), None),
            Merge::Sync => (None, None),
            Merge::SourceOverlap(overlap) => (None, Some(overlap)),
        };
        let possible = match &mut check {
            Some(check) => {
                let file = (check.file_entries, check.part);
                possible_duplicates(&bookings, &incoming, &entries, &recognised, check.taken, file)
            }
            None => vec![None; incoming.len()],
        };
        let verdicts = match &overlap {
            Some(overlap) => {
                let compared = self.bookings_to_compare(account_id);
                overlap::judge(&compared, &incoming, &entries, &recognised, overlap)
            }
            None => vec![None; incoming.len()],
        };
        let batched = match (&overlap, &check) {
            (Some(overlap), _) => {
                let matched = verdicts.iter().flatten().filter_map(Verdict::matched);
                let known: HashSet<usize> = matched.chain(recognised.iter().copied()).collect();
                let compared = self.bookings_to_compare(account_id).stored.into_iter();
                let compared = compared.filter(|(_, tx)| overlap.compares(tx));
                batches::twice(compared, &incoming, |index| !known.contains(&index))
            }
            (None, Some(check)) => {
                let source = incoming.first().map(|tx| tx.provenance.source);
                let others = bookings.stored.iter().copied().filter(|(_, tx)| Some(tx.provenance.source) != source);
                // Those an entry of any statement of the file is.
                let taken = |index: usize| check.taken.contains(&self.transactions[index].id);
                batches::twice(others, &incoming, |index| !taken(index))
            }
            (None, None) => HashSet::new(),
        };
        drop(bookings);
        match &mut check {
            None => self.note_reported_by_bank(&recognised),
            Some(check) => {
                // Taken for the file's later statements too.
                check.taken.extend(recognised.iter().map(|&index| self.transactions[index].id));
                if let Some(batch) = check.batch {
                    self.note_also_in(recognised.iter().copied(), batch);
                }
            }
        }
        let own_iban = account.as_ref().and_then(|account| account.iban.as_deref());
        let first_inserted = self.transactions.len();
        let mut skipped = Vec::new();
        // The overlap's possible duplicates, by id, and the entries it
        // matched, held back until it is clear they succeed no pending entry
        // (see `overlap`).
        let mut flagged = HashSet::new();
        let mut held = Vec::new();
        let mut held_for = Vec::new();
        let new_source = overlap.as_ref().map(|overlap| overlap.source);
        let after_switch = overlap.as_ref().is_some_and(|overlap| overlap.others == Others::EarlierSource);
        let judged = possible.into_iter().zip(verdicts);
        for (position, ((mut tx, entry), (possible, verdict))) in
            incoming.into_iter().zip(entries).zip(judged).enumerate()
        {
            let asked_about = possible.is_some();
            if let (Some(check), Some((index, existing, confidence))) = (&mut check, possible) {
                check.taken.insert(existing);
                let candidate = PossibleDuplicate {
                    statement: check.statement,
                    entry: check.entries[position],
                    existing,
                    confidence,
                };
                check.found.push(candidate);
                match check.decisions.decision(&candidate) {
                    Some(DuplicateDecision::Skip) => {
                        check.left_out += 1;
                        skipped.push(index);
                        continue;
                    }
                    Some(DuplicateDecision::Import) => {}
                    // Imported, so that nothing is left out the user didn't
                    // see, and noted, so that it can be found.
                    None => mark_possible_duplicate(&mut tx),
                }
            }
            match verdict {
                Some(Verdict::Matched(booking)) => {
                    tx.id = next_id;
                    self.mark_transaction_ids_used(next_id);
                    next_id = next_id.saturating_add(1);
                    held.push(tx);
                    held_for.push(booking);
                    continue;
                }
                Some(Verdict::Unmatched) => {
                    mark_possible_duplicate(&mut tx);
                    flagged.insert(next_id);
                }
                None => {}
            }
            if entry == Entry::New && batched.contains(&position) {
                mark_possible_duplicate(&mut tx);
                if !asked_about {
                    flagged.insert(next_id);
                }
            }
            if entry != Entry::New {
                outcome.duplicates += 1;
                if let Entry::Is { index, text_lost } = entry {
                    // By a key that may be unique only among these entries.
                    if new_source.is_some() {
                        self.note_also_reported(index, &tx);
                    }
                    let completed = completed(&self.transactions[index], &tx, own_iban, text_lost);
                    outcome.completed += usize::from(completed.is_some());
                    if let Some(completed) = completed {
                        self.transactions.replace(index, completed);
                    }
                }
                continue;
            }
            tx.id = next_id;
            self.mark_transaction_ids_used(next_id);
            next_id = next_id.saturating_add(1);
            self.transactions.push(tx);
            outcome.inserted += 1;
        }

        if let Some(batch) = check.and_then(|check| check.batch) {
            self.note_also_in(skipped.into_iter(), batch);
        }

        // Successors of the replaced pending entries first, then of the
        // other pending entries of the account, which only a booking that
        // clearly succeeds them replaces. The held entries come last, each
        // only for a pending entry no other entry succeeds.
        let first_held = self.transactions.len();
        let held_count = held.len();
        self.transactions.extend(held);
        let mut taken = vec![false; first_held - first_inserted];
        let same_content = |old: &Transaction, new: &Transaction| {
            old.provenance.fingerprint.is_some_and(|f| Some(f.key) == new.provenance.fingerprint.map(|f| f.key))
                || earlier.as_ref().is_some_and(|earlier| earlier.read_as(old, new).is_some())
        };
        let inserted = &self.transactions[first_inserted..first_held];
        let mut successors = find_successors(&stale, inserted, &mut taken, Replacement::Due, &same_content);
        let remaining_pending: Vec<Arc<Transaction>> = self.transactions[..first_inserted]
            .iter()
            .filter(|tx| tx.account_id == account_id && is_synced_pending(tx) && !is_listed(tx))
            .cloned()
            .collect();
        let mut succeeded = find_successors(
            &remaining_pending,
            &self.transactions[first_inserted..first_held],
            &mut taken,
            Replacement::IfSucceeded,
            &same_content,
        );
        // A held entry that succeeds a pending entry of another source is its
        // booking and stays. One that succeeds the new source's own
        // pending entry is the booking the account has: it goes, and so does
        // that pending entry, whose user data moves to the booking.
        let mut held_taken = vec![false; held_count];
        let mut held_dropped = vec![false; held_count];
        let mut to_booking: Vec<(Arc<Transaction>, usize)> = Vec::new();
        if held_count > 0 {
            let held = &self.transactions[first_held..];
            let offset = first_held - first_inserted;
            for own in [false, true] {
                for (pending, found, replacement) in [
                    (&stale, &mut successors, Replacement::Due),
                    (&remaining_pending, &mut succeeded, Replacement::IfSucceeded),
                ] {
                    let open: Vec<usize> = (0..pending.len())
                        .filter(|&i| found[i].is_none() && (Some(pending[i].provenance.source) == new_source) == own)
                        .collect();
                    let unpaired: Vec<Arc<Transaction>> = open.iter().map(|&i| Arc::clone(&pending[i])).collect();
                    let paired = find_successors(&unpaired, held, &mut held_taken, replacement, &same_content);
                    for (i, successor) in open.into_iter().zip(paired) {
                        match (own, successor) {
                            (false, successor) => found[i] = successor.map(|index| offset + index),
                            (true, Some(index)) => {
                                held_dropped[index] = true;
                                to_booking.push((Arc::clone(&pending[i]), held_for[index]));
                            }
                            (true, None) => {}
                        }
                    }
                }
            }
        }
        if !after_switch {
            // A file had the pending entry, a file the booking: it may be both.
            for i in (0..held_count).filter(|&i| held_taken[i] && !held_dropped[i]) {
                let kept = self.transactions.make_mut(first_held + i);
                mark_possible_duplicate(kept);
                flagged.insert(kept.id);
            }
        }
        let handed: HashSet<u64> = to_booking.iter().map(|(pending, _)| pending.id).collect();
        for (pending, booking) in &to_booking {
            self.hand_over(pending, *booking);
            outcome.removed_pending += 1;
        }

        let mut replaced_ids = handed.clone();
        // A mark stays on the successor of the new source's own pending
        // entry: that one may have been a duplicate too. And on that of a
        // file's, where files are compared.
        let earlier_source = |old: &Transaction| after_switch && Some(old.provenance.source) != new_source;
        // Marked entries that succeed an entry marked before (a pending entry
        // listed again, or booked): the summary named them already.
        let mut marked_before = HashSet::new();
        let mut note_marked_before = |old: &Transaction, successor: &Transaction| {
            if old.extras.has(keys::POSSIBLE_DUPLICATE) {
                marked_before.insert(successor.id);
            }
        };
        for (old, successor) in remaining_pending.iter().zip(succeeded) {
            if let Some(index) = successor {
                self.hand_over(old, first_inserted + index);
                if earlier_source(old) {
                    self.not_a_duplicate(first_inserted + index, &mut flagged);
                } else {
                    note_marked_before(old, &self.transactions[first_inserted + index]);
                }
                replaced_ids.insert(old.id);
                outcome.successors += 1;
            }
        }
        let mut gone = HashSet::new();
        for (old, successor) in stale.into_iter().zip(successors) {
            match successor {
                _ if handed.contains(&old.id) => {}
                Some(index) => {
                    self.hand_over(&old, first_inserted + index);
                    if earlier_source(&old) {
                        self.not_a_duplicate(first_inserted + index, &mut flagged);
                    } else {
                        note_marked_before(&old, &self.transactions[first_inserted + index]);
                    }
                    outcome.successors += 1;
                }
                None if self.has_user_data(&old) => {
                    self.transactions.push(Arc::unwrap_or_clone(old));
                    outcome.kept_pending += 1;
                }
                None => {
                    gone.insert(old.id);
                    outcome.removed_pending += 1;
                }
            }
        }
        if !gone.is_empty() {
            self.forget_transactions(|id| gone.contains(&id));
        }
        // A held entry that succeeds a pending entry is its booking; any
        // other is the booking the account has from its earlier source: that
        // one stands for the bank's from now on.
        let left_out: Vec<usize> = (0..held_count).filter(|&i| !held_taken[i] || held_dropped[i]).collect();
        self.note_reported_by_bank(&left_out.iter().map(|&i| held_for[i]).collect());
        outcome.matched = MatchedElsewhere::of(
            left_out.iter().map(|&i| (&*self.transactions[first_held + i], &*self.transactions[held_for[i]])),
        );
        let mut unused: HashSet<u64> = HashSet::with_capacity(left_out.len());
        for i in left_out {
            let entry = Arc::clone(&self.transactions[first_held + i]);
            self.note_also_reported(held_for[i], &entry);
            unused.insert(entry.id);
        }
        outcome.inserted += held_count - unused.len();
        outcome.duplicates += unused.len();
        replaced_ids.extend(unused);
        if !replaced_ids.is_empty() {
            self.transactions.retain(|tx| !replaced_ids.contains(&tx.id));
        }
        outcome.flagged = flagged.difference(&marked_before).count();
        outcome
    }

    /// Takes the overlap's mark of a possible duplicate (one of `flagged`)
    /// off the transaction at `index`, which succeeds a pending entry: the
    /// source of that hadn't booked it.
    fn not_a_duplicate(&mut self, index: usize, flagged: &mut HashSet<u64>) {
        if flagged.remove(&self.transactions[index].id) {
            let tx = self.transactions.make_mut(index);
            let mut extras = tx.extras.edit();
            extras.remove(keys::POSSIBLE_DUPLICATE.number());
            tx.extras = extras.build();
        }
    }

    /// The bookings `merge_transactions` recognises entries for
    /// `account_id` among: what this account's data brought in before,
    /// wherever the user has moved it since (and nothing other accounts'
    /// data brought in), and what the user deleted of it.
    fn bookings_of(&self, account_id: u64) -> Bookings<'_> {
        let of_account = |tx: &Transaction| match tx.provenance.origin_account_id {
            Some(origin) => origin == account_id,
            None => tx.account_id == account_id,
        };
        Bookings {
            stored: self.transactions.iter().enumerate().filter(|(_, tx)| of_account(tx)).collect(),
            dismissed: self.dismissed_bookings.iter().filter(|d| d.account_id == account_id).collect(),
        }
    }

    /// Those an entry for `account_id` may be a copy of: what its data
    /// brought in, and what the user moved into it. No entry is recognised as
    /// one of the latter, as the other account may have a like one of its own.
    fn bookings_to_compare(&self, account_id: u64) -> Bookings<'_> {
        let of_account =
            |tx: &Transaction| tx.account_id == account_id || tx.provenance.origin_account_id == Some(account_id);
        let stored = self.transactions.iter().enumerate().filter(|(_, tx)| of_account(tx));
        Bookings { stored: stored.collect(), dismissed: Vec::new() }
    }

    /// What a merge of `incoming` into `account_id` would recognise, without
    /// merging: the ids of the stored transactions entries are (or may be),
    /// and the new entries' keys. For pairing the possible duplicates of
    /// every statement of a file with what all of them recognise.
    pub(crate) fn recognised_by(
        &self,
        account_id: u64,
        mut incoming: Vec<Transaction>,
    ) -> (HashSet<u64>, Vec<BookingKey>) {
        prepare(&mut incoming, account_id);
        let account = self.account(account_id).cloned();
        let earlier = account.as_ref().and_then(EarlierReading::of);
        let Recognised { entries, stored } = recognise(&self.bookings_of(account_id), &incoming, earlier.as_ref());
        let ids = stored.into_iter().map(|index| self.transactions[index].id).collect();
        let new = incoming.iter().zip(&entries).filter(|(_, entry)| **entry == Entry::New);
        (ids, new.map(|(tx, _)| BookingKey::of(tx)).collect())
    }

    /// Notes on the stored transactions at `indices` that another import
    /// brought in that the import `batch` holds them too
    /// ([`crate::ImportedIn::also_in`]): after the holders named already,
    /// in the place of one whose record is gone if the list is full.
    fn note_also_in(&mut self, indices: impl Iterator<Item = usize>, batch: u64) {
        let Some(later) = std::num::NonZeroU64::new(batch) else { return };
        for index in indices {
            let Some(imported) = self.transactions[index].provenance.import_batch.as_ref() else { continue };
            if imported.batch == batch || imported.also_in.contains(&later) {
                continue;
            }
            let mut holders = imported.also_in.to_vec();
            if holders.len() >= crate::ImportedIn::MAX_HOLDERS {
                match holders.iter().position(|holder| self.import_batch(holder.get()).is_none()) {
                    Some(gone) => _ = holders.remove(gone),
                    None => continue,
                }
            }
            holders.push(later);
            if let Some(imported) = &mut self.transactions.make_mut(index).provenance.import_batch {
                imported.also_in = holders.into_boxed_slice();
            }
        }
    }

    /// Notes on the stored booking at `index` of another source how the
    /// bank connection of `entry`, which was taken for it, reports it
    /// ([`also_reported`]).
    fn note_also_reported(&mut self, index: usize, entry: &Transaction) {
        if let Some(noted) = also_reported::noted(&self.transactions[index], entry) {
            self.transactions.replace(index, noted);
        }
    }

    /// Notes on the stored transactions at `indices` that an import brought
    /// in that a bank sync has reported them as well
    /// ([`crate::ImportedIn::reported_by_bank`]).
    fn note_reported_by_bank(&mut self, indices: &HashSet<usize>) {
        for &index in indices {
            if self.transactions[index]
                .provenance
                .import_batch
                .as_ref()
                .is_some_and(|imported| !imported.reported_by_bank)
            {
                if let Some(imported) = &mut self.transactions.make_mut(index).provenance.import_batch {
                    imported.reported_by_bank = true;
                }
            }
        }
    }

    /// Moves what the user added to the replaced pending entry `old`, and
    /// what only it said about the payment, onto the transaction at `index`
    /// that succeeds it.
    fn hand_over(&mut self, old: &Transaction, index: usize) {
        let new_id = self.transactions[index].id;
        let successor = self.transactions.make_mut(index);
        take_over_user_data(successor, old);
        inherit(successor, old);
        for attachment in &mut self.attachments {
            if attachment.transaction_id == Some(old.id) {
                attachment.transaction_id = Some(new_id);
            }
        }
        self.move_depot_payment(old.id, new_id);
        self.rename_transaction(old.id, new_id);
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
            cross_keys: cross_key_texts(tx).into_iter().chain(also_reported::deleted_note(tx)).collect(),
        });
        let of_account = || self.dismissed_bookings.iter().enumerate().filter(|(_, d)| d.account_id == account_id);
        if of_account().count() > MAX_DISMISSED_PER_ACCOUNT {
            if let Some((oldest, _)) = of_account().min_by_key(|(_, d)| d.booking_date) {
                self.dismissed_bookings.remove(oldest);
            }
        }
    }

    /// Whether the user added anything to `tx`.
    pub(crate) fn has_user_data(&self, tx: &Transaction) -> bool {
        tx.category_id.is_some()
            || tx.transfer.is_some()
            || tx.comment.is_some()
            || tx.checkmark
            || self.attachments.iter().any(|attachment| attachment.transaction_id == Some(tx.id))
            || self.has_depot_decision(tx.id)
    }
}

/// For each entry of `incoming`, the stored transaction (by index and id)
/// it may be as a possible duplicate, and how sure that is: only for new
/// entries (`entries`), and only booked transactions of another source than
/// the entry's that no entry is (`recognised`) and that the import didn't
/// take otherwise (`taken`); `file` are the new entries of the whole file
/// into the account, and the part `incoming` is.
fn possible_duplicates(
    bookings: &Bookings<'_>,
    incoming: &[Transaction],
    entries: &[Entry],
    recognised: &HashSet<usize>,
    taken: &HashSet<u64>,
    (file, part): (&FileEntries, usize),
) -> Vec<Option<(usize, u64, duplicates::DuplicateConfidence)>> {
    let mut result = vec![None; incoming.len()];
    // The entries of a file share their source; any that didn't would be
    // paired among their own source's.
    let mut sources: Vec<TransactionSource> = Vec::new();
    for (tx, _) in incoming.iter().zip(entries).filter(|(_, entry)| **entry == Entry::New) {
        if !sources.contains(&tx.provenance.source) {
            sources.push(tx.provenance.source);
        }
    }
    let mut paired: HashSet<u64> = HashSet::new();
    for source in sources {
        let stored: Vec<(usize, &Transaction)> = bookings
            .stored
            .iter()
            .copied()
            .filter(|(index, tx)| {
                tx.status.is_booked()
                    && tx.provenance.source != source
                    && !recognised.contains(index)
                    && !taken.contains(&tx.id)
                    && !paired.contains(&tx.id)
            })
            .collect();
        let transactions: Vec<&Transaction> = stored.iter().map(|(_, tx)| *tx).collect();
        let positions: Vec<usize> = (0..incoming.len())
            .filter(|&i| entries[i] == Entry::New && incoming[i].provenance.source == source)
            .collect();
        let new: Vec<&Transaction> = positions.iter().map(|&i| &incoming[i]).collect();
        for (position, found) in positions.into_iter().zip(duplicates::pair(&transactions, &new, file, part)) {
            if let Some((paired_with, confidence)) = found {
                let (index, tx) = stored[paired_with];
                paired.insert(tx.id);
                result[position] = Some((index, tx.id, confidence));
            }
        }
    }
    result
}

/// Marks `tx` as a possible duplicate (`keys::POSSIBLE_DUPLICATE`).
fn mark_possible_duplicate(tx: &mut Transaction) {
    let mut extras = tx.extras.edit();
    extras.mark(keys::POSSIBLE_DUPLICATE, true);
    tx.extras = extras.build();
}

/// Whether `tx` is a provisional pending entry: one from a bank sync or a
/// file (e.g. MT942), which later data replaces. Manual entries never are.
fn is_synced_pending(tx: &Transaction) -> bool {
    !tx.status.is_booked()
        && matches!(tx.provenance.source, TransactionSource::BankSync { .. } | TransactionSource::FileImport(_))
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

/// Whether the second transaction succeeds the first.
type Criterion<'a> = &'a dyn Fn(&Transaction, &Transaction) -> bool;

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
    stale: &[Arc<Transaction>],
    inserted: &[Arc<Transaction>],
    taken: &mut [bool],
    replacement: Replacement,
    same_content: Criterion<'_>,
) -> Vec<Option<usize>> {
    let same_ref: Criterion = &|old, new| {
        old.provenance.bank_ref.is_some()
            && old.provenance.bank_ref == new.provenance.bank_ref
            && old.booking_date.days_until(new.booking_date).abs() <= MAX_PENDING_SHIFT_DAYS
    };
    let same_end_to_end: Criterion = &|old, new| {
        old.amount == new.amount
            && end_to_end_reference(old).is_some_and(|r| new.end_to_end_reference.as_deref() == Some(r))
    };
    let same_amount_and_party: Criterion = &|old, new| old.amount == new.amount && same_party_nearby(old, new);
    let same_party: Criterion =
        &|old, new| old.amount.currency() == new.amount.currency() && same_party_nearby(old, new);
    let criteria: [(Criterion, bool); 5] = [
        (same_ref, false),
        (same_end_to_end, false),
        (same_content, false),
        (same_amount_and_party, false),
        (same_party, true),
    ];

    // A pending entry that stays unless succeeded may still be pending: a
    // booking of the same amount and counterparty dated before it is an
    // earlier purchase (the same coffee twice a week), not its booking.
    let booked_later_same_amount_and_party: Criterion =
        &|old, new| new.booking_date >= old.booking_date && old.amount == new.amount && same_party_nearby(old, new);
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

/// The end-to-end reference of `tx`, unless it stands for a missing one.
fn end_to_end_reference(tx: &Transaction) -> Option<&str> {
    let reference = tx.end_to_end_reference.as_deref()?;
    (!PLACEHOLDER_REFERENCES.iter().any(|p| reference.eq_ignore_ascii_case(p))).then_some(reference)
}

/// The counterparty of `tx` for comparing, ignoring case and spacing; `None`
/// without one.
fn party(tx: &Transaction) -> Option<String> {
    let party = tx.counterparty.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    (!party.is_empty()).then_some(party)
}

/// Same (non-empty) counterparty, ignoring case and spacing, and dates at
/// most [`MAX_PENDING_SHIFT_DAYS`] apart.
fn same_party_nearby(old: &Transaction, new: &Transaction) -> bool {
    party(old).is_some_and(|old| party(new) == Some(old))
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
