/* import/records.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the database keeps about imports: a record of each import of a
//! file ([`ImportBatch`]), which its new transactions name
//! (`TransactionProvenance::import_batch`), and the user's saved ways to
//! read table files ([`SavedImportProfile`]). Both are part of the on-disk
//! format, like everything in `crate::model`.

use serde::{Deserialize, Serialize};

use crate::consistency::Entity;
use crate::database::allocate_id;
use crate::{Database, ImportFormat, Timestamp};
use kontofux_model::text::is_invisible_format;
use kontofux_model::ImportProfile;

/// Most import records kept: recording one more drops the oldest record;
/// its transactions stay.
pub const MAX_IMPORT_BATCHES: usize = 1_000;

/// Longest file name an import record keeps, in bytes.
pub const MAX_IMPORT_FILE_NAME_LEN: usize = 255;

/// One import of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportBatch {
    pub id: u64,
    pub imported_at: Timestamp,
    /// The file's name, for display only (never used as a path): at most
    /// [`MAX_IMPORT_FILE_NAME_LEN`] bytes, without control characters or
    /// invisible formatting.
    pub file_name: String,
    pub format: ImportFormat,
    /// How a table file was read; `None` for the other formats and for a
    /// mapping the user didn't save.
    pub profile: Option<ProfileUsed>,
    /// The accounts it went into, ascending.
    pub accounts: Vec<u64>,
    /// What the import did; removing it ("Remove Import") leaves them as
    /// they are (`Database::transactions_of_import` counts what is left).
    pub counts: ImportCounts,
}

/// The import profile an import used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileUsed {
    /// One built into Kontofux, by its id and version.
    BuiltIn { id: String, version: u32 },
    /// One of the user's ([`SavedImportProfile::id`]); it may have been
    /// deleted since.
    Saved(u64),
}

/// What an import did with the entries of its file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCounts {
    /// New transactions it added.
    pub added: u32,
    /// Entries Kontofux already had.
    pub known: u32,
    /// Possible duplicates of other sources' bookings the user left out.
    pub skipped: u32,
    /// Rows that couldn't be read.
    pub unreadable: u32,
}

/// One of the user's import profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedImportProfile {
    pub id: u64,
    pub profile: ImportProfile,
    /// The account the last file read with it went into: preselected for
    /// the next one. Cleared when that account is deleted.
    pub last_account: Option<u64>,
}

/// `name` as an import record keeps it, and as a list shows a file of
/// unknown origin: control characters and invisible formatting replaced,
/// cut to [`MAX_IMPORT_FILE_NAME_LEN`] bytes at a character boundary.
pub fn displayable_file_name(name: &str) -> String {
    let invisible = |c: char| c.is_control() || is_invisible_format(c) || matches!(c, '\u{00AD}' | '\u{180E}');
    let mut kept = String::new();
    for c in name.chars().map(|c| if invisible(c) { char::REPLACEMENT_CHARACTER } else { c }) {
        if kept.len() + c.len_utf8() > MAX_IMPORT_FILE_NAME_LEN {
            break;
        }
        kept.push(c);
    }
    kept
}

impl Database {
    /// The records of imports, oldest first.
    pub fn import_batches(&self) -> &[ImportBatch] {
        &self.import_batches
    }

    pub fn import_batch(&self, id: u64) -> Option<&ImportBatch> {
        self.import_batches.iter().find(|batch| batch.id == id)
    }

    /// Records an import of the file `file_name` into `accounts` (unknown
    /// ones left out) and returns the record's id, for its new transactions'
    /// `TransactionProvenance::import_batch`. Keeps at most
    /// [`MAX_IMPORT_BATCHES`] records: the oldest go.
    pub fn record_import_batch(
        &mut self,
        imported_at: Timestamp,
        file_name: &str,
        format: ImportFormat,
        profile: Option<ProfileUsed>,
        mut accounts: Vec<u64>,
        counts: ImportCounts,
    ) -> u64 {
        accounts.sort_unstable();
        accounts.dedup();
        accounts.retain(|&id| self.account(id).is_some());
        let taken = self.highest_id_taken(Entity::ImportBatch);
        let id = allocate_id(&mut self.next_ids.import_batch, taken.into_iter());
        let file_name = displayable_file_name(file_name);
        self.import_batches.push(ImportBatch { id, imported_at, file_name, format, profile, accounts, counts });
        let excess = self.import_batches.len().saturating_sub(MAX_IMPORT_BATCHES);
        self.import_batches.drain(..excess);
        id
    }

    /// The user's import profiles, in the order they were saved.
    pub fn import_profiles(&self) -> &[SavedImportProfile] {
        &self.import_profiles
    }

    pub fn import_profile(&self, id: u64) -> Option<&SavedImportProfile> {
        self.import_profiles.iter().find(|saved| saved.id == id)
    }

    /// Saves `profile` as a new one of the user's; returns its id.
    /// `last_account` is kept only if the account exists.
    pub fn add_import_profile(&mut self, profile: ImportProfile, last_account: Option<u64>) -> u64 {
        let last_account = last_account.filter(|&account| self.account(account).is_some());
        let taken = self.highest_id_taken(Entity::ImportProfile);
        let id = allocate_id(&mut self.next_ids.import_profile, taken.into_iter());
        self.import_profiles.push(SavedImportProfile { id, profile, last_account });
        id
    }

    /// Changes the user's import profile `id` to `profile`, preselecting
    /// `last_account` (kept only if the account exists). Returns whether it
    /// existed.
    pub fn update_import_profile(&mut self, id: u64, profile: ImportProfile, last_account: Option<u64>) -> bool {
        let last_account = last_account.filter(|&account| self.account(account).is_some());
        match self.import_profiles.iter_mut().find(|saved| saved.id == id) {
            Some(saved) => {
                (saved.profile, saved.last_account) = (profile, last_account);
                true
            }
            None => false,
        }
    }

    /// Deletes the user's import profile `id`. The records of imports that
    /// used it keep naming it. Returns whether it existed.
    pub fn remove_import_profile(&mut self, id: u64) -> bool {
        let before = self.import_profiles.len();
        self.import_profiles.retain(|saved| saved.id != id);
        self.import_profiles.len() != before
    }

    /// Forgets the deleted account `id` in what imports keep: a record that
    /// named only it goes (it has no transactions left), and a profile no
    /// longer preselects it.
    pub(crate) fn forget_account_in_imports(&mut self, id: u64) {
        for batch in &mut self.import_batches {
            batch.accounts.retain(|&account| account != id);
        }
        self.import_batches.retain(|batch| !batch.accounts.is_empty());
        for saved in self.import_profiles.iter_mut().filter(|saved| saved.last_account == Some(id)) {
            saved.last_account = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consistency::Inconsistency;
    use crate::test_support::sample_import_profile;
    use crate::{AccountType, Currency, Money};

    fn database_with_accounts(count: u64) -> Database {
        let mut database = Database::empty();
        for i in 0..count {
            database.add_account("Group", format!("Account {i}"), AccountType::Checking, Money::zero(Currency::EUR));
        }
        database
    }

    fn record(database: &mut Database, accounts: Vec<u64>) -> u64 {
        let counts = ImportCounts { added: 3, known: 1, skipped: 0, unreadable: 2 };
        database.record_import_batch(Timestamp(1_780_000_000), "export.csv", ImportFormat::Csv, None, accounts, counts)
    }

    #[test]
    fn a_record_keeps_its_existing_accounts_once_each_in_order() {
        let mut database = database_with_accounts(2);
        let id = record(&mut database, vec![2, 99, 1, 2]);
        let batch = database.import_batch(id).unwrap();
        assert_eq!(batch.accounts, [1, 2]);
        assert_eq!(batch.format, ImportFormat::Csv);
        assert_eq!(batch.counts.unreadable, 2);
        assert_eq!(batch.file_name, "export.csv");
    }

    #[test]
    fn ids_of_records_are_never_handed_out_twice() {
        let mut database = database_with_accounts(1);
        let first = record(&mut database, vec![1]);
        assert!(database.remove_account(1));
        assert!(database.import_batches().is_empty(), "its only account is gone");
        let id = database.add_account("Group", "New".into(), AccountType::Cash, Money::zero(Currency::EUR));
        assert!(record(&mut database, vec![id]) > first);
    }

    /// The oldest records go; nothing else changes.
    #[test]
    fn at_most_the_newest_thousand_records_are_kept() {
        let mut database = database_with_accounts(1);
        let ids: Vec<u64> = (0..MAX_IMPORT_BATCHES + 2).map(|_| record(&mut database, vec![1])).collect();
        assert_eq!(database.import_batches().len(), MAX_IMPORT_BATCHES);
        assert_eq!(database.import_batches()[0].id, ids[2]);
        assert_eq!(database.import_batches().last().unwrap().id, *ids.last().unwrap());
    }

    #[test]
    fn a_file_name_is_kept_for_display_only() {
        assert_eq!(displayable_file_name("Umsätze 2026.csv"), "Umsätze 2026.csv");
        assert_eq!(displayable_file_name("a\nb\u{202E}vsc.exe"), "a\u{FFFD}b\u{FFFD}vsc.exe");
        assert_eq!(displayable_file_name("x\u{200B}y\u{2066}z\u{FEFF}"), "x\u{FFFD}y\u{FFFD}z\u{FFFD}");
        let long = "ä".repeat(200);
        let kept = displayable_file_name(&long);
        assert_eq!(kept.len(), 254, "a whole character more would pass the limit");
        assert_eq!(displayable_file_name(&"a".repeat(300)).len(), MAX_IMPORT_FILE_NAME_LEN);
        assert_eq!(displayable_file_name(&"a".repeat(MAX_IMPORT_FILE_NAME_LEN)).len(), MAX_IMPORT_FILE_NAME_LEN);
    }

    #[test]
    fn deleting_an_account_leaves_the_records_of_other_accounts_and_clears_preselections() {
        let mut database = database_with_accounts(2);
        let both = record(&mut database, vec![1, 2]);
        let first_only = record(&mut database, vec![1]);
        let profile = database.add_import_profile(sample_import_profile(), Some(1));
        let other = database.add_import_profile(sample_import_profile(), Some(2));

        assert!(database.remove_account(1));

        assert_eq!(database.import_batch(both).unwrap().accounts, [2]);
        assert!(database.import_batch(first_only).is_none());
        assert_eq!(database.import_profile(profile).unwrap().last_account, None);
        assert_eq!(database.import_profile(other).unwrap().last_account, Some(2));
        assert!(database.consistency_report().is_clean(), "{}", database.consistency_report());
    }

    /// A file made elsewhere whose counters are behind: an id a
    /// transaction or a record still names is never handed out again, so
    /// a new import is never taken for an old one.
    #[test]
    fn ids_still_named_are_never_handed_out_again() {
        let mut database = database_with_accounts(1);
        let profile = database.add_import_profile(sample_import_profile(), None);
        let used = Some(ProfileUsed::Saved(profile));
        let named = database.record_import_batch(Timestamp(0), "a.csv", ImportFormat::Csv, used, vec![1], counts());
        let batch = record(&mut database, vec![1]);
        assert!(batch > named);
        let imported = crate::Transaction {
            provenance: crate::TransactionProvenance {
                import_batch: Some(crate::ImportedIn::new(batch)),
                ..Default::default()
            },
            ..crate::Transaction::default()
        };
        database.add_transaction(1, imported).unwrap();
        // The newest record was pruned, the profile deleted, and the
        // counters were lost (as a hand-made file may have them): only a
        // transaction names the record, only a record the profile.
        database.import_batches.retain(|record| record.id != batch);
        assert!(database.remove_import_profile(profile));
        database.next_ids.import_batch = 0;
        database.next_ids.import_profile = 0;
        assert_eq!(database.consistency_report().count(Inconsistency::CounterBehind(Entity::ImportBatch)), 1);
        assert_eq!(database.consistency_report().count(Inconsistency::CounterBehind(Entity::ImportProfile)), 1);

        assert_eq!(record(&mut database, vec![1]), batch + 1);
        assert_eq!(database.add_import_profile(sample_import_profile(), None), profile + 1);

        database.next_ids.import_batch = 0;
        database.next_ids.import_profile = 0;
        assert_eq!(database.raise_counters_behind(), 2);
        assert_eq!((database.next_ids.import_batch, database.next_ids.import_profile), (batch + 2, profile + 2));
        assert!(database.consistency_report().is_clean(), "{}", database.consistency_report());
    }

    fn counts() -> ImportCounts {
        ImportCounts::default()
    }

    #[test]
    fn profiles_are_saved_and_deleted_by_id() {
        let mut database = database_with_accounts(1);
        let first = database.add_import_profile(sample_import_profile(), Some(7));
        assert_eq!(database.import_profile(first).unwrap().last_account, None, "no such account");
        let second = database.add_import_profile(sample_import_profile(), Some(1));
        assert!(second > first);
        assert!(database.remove_import_profile(first));
        assert!(!database.remove_import_profile(first));
        let ids: Vec<u64> = database.import_profiles().iter().map(|saved| saved.id).collect();
        assert_eq!(ids, [second]);
        assert!(database.add_import_profile(sample_import_profile(), None) > second, "ids are not reused");
    }

    #[test]
    fn a_profile_is_changed_in_place() {
        let mut database = database_with_accounts(1);
        let id = database.add_import_profile(sample_import_profile(), None);
        let renamed = ImportProfile { name: "Andere Bank".into(), ..sample_import_profile() };
        assert!(database.update_import_profile(id, renamed.clone(), Some(1)));
        let saved = database.import_profile(id).unwrap();
        assert_eq!((&saved.profile, saved.last_account), (&renamed, Some(1)));
        assert!(database.update_import_profile(id, renamed.clone(), Some(9)));
        assert_eq!(database.import_profile(id).unwrap().last_account, None, "no such account");
        assert!(!database.update_import_profile(id + 1, renamed, None));
        assert_eq!(database.import_profiles().len(), 1);
    }
}
