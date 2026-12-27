/* import/removal.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! "Remove Import": taking the transactions an import brought in out again,
//! later, from the import history. Only those that are still as the import
//! stored them go; what the user has worked on stays (see
//! [`ImportRemoval`]), and so does what a bank sync has reported since. One
//! a later recorded import holds too is handed over to that import. The
//! removed ones are not remembered as deleted, so the file can be imported
//! again; a payment order or a depot entry matched with one loses that
//! match, as with a deletion. What the import changed beyond its own
//! transactions stays: details it completed on transactions that were
//! there, a balance it took over, pending entries its bookings replaced, a
//! payment order's recorded state. The record's counts stay what the import
//! did; [`Database::transactions_of_import`] says how many of its
//! transactions are left.

use std::collections::{HashMap, HashSet};

use crate::{Database, Date, Money, MoneyError, Transaction, TransactionSource};

/// What removing an import does with the transactions it brought in, each
/// list by transaction id, in stored order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportRemoval {
    /// Still as the import stored them: removed.
    pub removed: Vec<u64>,
    /// Changed by the user since: edited, moved to another account, given a
    /// category, a transfer mark, a comment, the reviewed mark or an
    /// attachment, marked as a recurring payment, or linked to a security
    /// entry. Kept.
    pub changed: Vec<u64>,
    /// Reported by a bank sync since: they stand for the bank's bookings,
    /// which the next sync wouldn't bring back. Kept.
    pub reported_by_bank: Vec<u64>,
    /// Unchanged, but a later import still in the history holds them too
    /// ([`crate::ImportedIn::also_in`]): kept as that import's.
    pub also_imported: Vec<u64>,
    /// Unchanged, but the user deleted a booking of the bank's that may be
    /// the same: no sync brings that one again, so this may be the only copy
    /// left. Kept, also where they only happen to have the same amount within
    /// two weeks: one too many is seen and deleted, one lost isn't.
    pub bank_copy_deleted: Vec<u64>,
}

impl ImportRemoval {
    /// How many stay.
    pub fn kept(&self) -> usize {
        self.still_named() + self.also_imported.len()
    }

    /// How many stay with the import: then its record stays too.
    fn still_named(&self) -> usize {
        self.changed.len() + self.reported_by_bank.len() + self.bank_copy_deleted.len()
    }
}

impl Database {
    /// What [`Self::remove_import`] would do with the import `batch`;
    /// `None` if there is no record of it.
    pub fn import_removal(&self, batch: u64) -> Option<ImportRemoval> {
        self.import_batch(batch)?;
        let deleted = DeletedOfBank::of(self);
        let mut removal = ImportRemoval::default();
        for tx in self.transactions.iter() {
            let Some(imported) = tx.provenance.import_batch.as_ref().filter(|imported| imported.batch == batch) else {
                continue;
            };
            let list = if imported.reported_by_bank {
                &mut removal.reported_by_bank
            } else if imported.edited || self.changed_since_import(tx) {
                &mut removal.changed
            } else if self.later_import(imported).is_some() {
                &mut removal.also_imported
            } else if deleted.may_be(tx) {
                &mut removal.bank_copy_deleted
            } else {
                &mut removal.removed
            };
            list.push(tx.id);
        }
        Some(removal)
    }

    /// Removes the transactions the import `batch` brought in that are
    /// still as it stored them, hands those a later import holds too over
    /// to it, and says what it did ([`ImportRemoval`]). The record goes too,
    /// unless transactions of it stay. `None` if there is no record of it;
    /// an error (and nothing changed) if a balance would overflow.
    pub fn remove_import(&mut self, batch: u64) -> Result<Option<ImportRemoval>, MoneyError> {
        let Some(removal) = self.import_removal(batch) else {
            return Ok(None);
        };
        let ids: HashSet<u64> = removal.removed.iter().copied().collect();
        self.remove_transactions_remembering(&ids, false)?;
        let handed_over: HashSet<u64> = removal.also_imported.iter().copied().collect();
        let later: Vec<(u64, crate::ImportedIn)> = self
            .transactions
            .iter()
            .filter(|tx| handed_over.contains(&tx.id))
            .filter_map(|tx| Some((tx.id, self.handed_over(tx.provenance.import_batch.as_ref()?)?)))
            .collect();
        for (id, membership) in later {
            if let Some(tx) = self.transactions.by_id_mut(id) {
                tx.provenance.import_batch = Some(membership);
            }
        }
        if removal.still_named() == 0 {
            self.import_batches.retain(|recorded| recorded.id != batch);
        }
        Ok(Some(removal))
    }

    /// How many transactions the import `batch` brought in are left (also
    /// those handed over to it), for its record in the history.
    pub fn transactions_of_import(&self, batch: u64) -> usize {
        self.transactions
            .iter()
            .filter(|tx| tx.provenance.import_batch.as_ref().is_some_and(|i| i.batch == batch))
            .count()
    }

    /// The first later import `imported` names that holds the transaction
    /// too and whose record is still there.
    fn later_import(&self, imported: &crate::ImportedIn) -> Option<u64> {
        let live = |later: u64| later != imported.batch && self.import_batch(later).is_some();
        imported.also_in.iter().map(|later| later.get()).find(|&later| live(later))
    }

    /// What the transaction `imported` describes becomes when its import is
    /// removed: the first live later import's, held also by the other live
    /// ones after it; `None` if no later import holds it.
    fn handed_over(&self, imported: &crate::ImportedIn) -> Option<crate::ImportedIn> {
        let first = self.later_import(imported)?;
        let rest = imported
            .also_in
            .iter()
            .copied()
            .skip_while(|later| later.get() != first)
            .skip(1)
            .filter(|later| later.get() != first && self.import_batch(later.get()).is_some())
            .collect();
        Some(crate::ImportedIn::handed_over(first, rest))
    }

    /// Whether the user changed `tx` since an import brought it in in a way
    /// its [`crate::ImportedIn::edited`] doesn't show: what they added to
    /// it, a move, or other content (an edit by other means).
    fn changed_since_import(&self, tx: &Transaction) -> bool {
        let moved = tx.provenance.origin_account_id.is_some_and(|origin| origin != tx.account_id);
        let content = tx.provenance.fingerprint.is_some_and(|stored| stored.key != tx.fingerprint_key());
        let recurring = self.report_settings.manual_recurring.iter().any(|marked| marked.transaction == tx.id);
        moved || content || recurring || self.has_user_data(tx)
    }
}

/// How many days a deleted booking of the bank's may lie from an entry of an
/// import that it may have been a copy of. More than bookings are compared
/// over: only the booking dates are known of it, and a file may give the day
/// of a purchase that the bank books a week later.
const DELETED_COPY_DAYS: i64 = 14;

/// The bookings from bank syncs the user deleted, by account and amount.
struct DeletedOfBank(HashMap<(u64, Money), Vec<Date>>);

impl DeletedOfBank {
    fn of(database: &Database) -> Self {
        let mut days: HashMap<(u64, Money), Vec<Date>> = HashMap::new();
        for deleted in database.dismissed_bookings.iter().filter(|deleted| deleted.booked) {
            if matches!(deleted.source, TransactionSource::BankSync { .. }) {
                days.entry((deleted.account_id, deleted.amount)).or_default().push(deleted.booking_date);
            }
        }
        Self(days)
    }

    /// Whether one of them may be the booking `tx`: of its amount, at most
    /// [`DELETED_COPY_DAYS`] days from it.
    fn may_be(&self, tx: &Transaction) -> bool {
        let account = tx.provenance.origin_account_id.unwrap_or(tx.account_id);
        let days = self.0.get(&(account, tx.amount));
        let near = |day: &Date| day.days_until(tx.booking_date).abs() <= DELETED_COPY_DAYS;
        tx.status.is_booked() && days.is_some_and(|days| days.iter().any(near))
    }
}

#[cfg(test)]
mod tests;
