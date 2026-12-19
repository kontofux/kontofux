/* import/removal.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! "Remove Import": taking the transactions an import brought in out again,
//! later, from the import history. Only those that are still as the import
//! stored them go; what the user has worked on stays (see
//! [`ImportRemoval`]), and so does what a bank sync has reported since. The
//! removed ones are not remembered as deleted, so the file can be imported
//! again. What the import changed beyond its own transactions stays: details
//! it completed on transactions that were there, a balance it took over,
//! payments it recognised, pending entries its bookings replaced.

use std::collections::HashSet;

use crate::{Database, MoneyError, Transaction};

/// What removing an import does with the transactions it brought in, each
/// list by transaction id, in stored order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportRemoval {
    /// Still as the import stored them: removed.
    pub removed: Vec<u64>,
    /// Changed by the user since: edited, moved to another account, given a
    /// category, a transfer mark, a comment, the reviewed mark or an
    /// attachment, or linked to a security entry. Kept.
    pub changed: Vec<u64>,
    /// Reported by a bank sync since: they stand for the bank's bookings,
    /// which the next sync wouldn't bring back. Kept.
    pub reported_by_bank: Vec<u64>,
}

impl ImportRemoval {
    /// How many stay.
    pub fn kept(&self) -> usize {
        self.changed.len() + self.reported_by_bank.len()
    }
}

impl Database {
    /// What [`Self::remove_import`] would do with the import `batch`;
    /// `None` if there is no record of it.
    pub fn import_removal(&self, batch: u64) -> Option<ImportRemoval> {
        self.import_batch(batch)?;
        let mut removal = ImportRemoval::default();
        for tx in self.transactions.iter() {
            let Some(imported) = tx.provenance.import_batch.filter(|imported| imported.batch == batch) else {
                continue;
            };
            let list = if imported.reported_by_bank {
                &mut removal.reported_by_bank
            } else if imported.edited || self.changed_since_import(tx) {
                &mut removal.changed
            } else {
                &mut removal.removed
            };
            list.push(tx.id);
        }
        Some(removal)
    }

    /// Removes the transactions the import `batch` brought in that are
    /// still as it stored them, and says what it did ([`ImportRemoval`]).
    /// The record goes too, unless transactions of it stay. `None` if there
    /// is no record of it; an error (and nothing changed) if a balance
    /// would overflow.
    pub fn remove_import(&mut self, batch: u64) -> Result<Option<ImportRemoval>, MoneyError> {
        let Some(removal) = self.import_removal(batch) else {
            return Ok(None);
        };
        let ids: HashSet<u64> = removal.removed.iter().copied().collect();
        self.remove_transactions_remembering(&ids, false)?;
        if removal.kept() == 0 {
            self.import_batches.retain(|recorded| recorded.id != batch);
        }
        Ok(Some(removal))
    }

    /// Whether the user changed `tx` since an import brought it in in a way
    /// its [`crate::ImportedIn::edited`] doesn't show: what they added to
    /// it, a move, or other content (an edit by other means).
    fn changed_since_import(&self, tx: &Transaction) -> bool {
        let moved = tx.provenance.origin_account_id.is_some_and(|origin| origin != tx.account_id);
        let content = tx.provenance.fingerprint.is_some_and(|stored| stored.key != tx.fingerprint_key());
        moved || content || self.has_user_data(tx)
    }
}

#[cfg(test)]
mod tests;
