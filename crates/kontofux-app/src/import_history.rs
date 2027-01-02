/* import_history.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Import History" → "Remove Import" decides and says (the dialog is
// the GNOME app's): the import's transactions that are still as it stored
// them go, as one change the user can undo, with a backup before it (of
// the reason "Before an import": a reason of its own would be a new kind
// of backup file name, which older versions list as unknown); those the
// user worked on, and those a bank sync reported since, stay, and those a
// later import holds too are handed over to it
// (`kontofux_core::ImportRemoval`). The dialog always asks first, with
// `removal_question`, which says what stays.

use std::collections::HashMap;

use kontofux_core::{BackupReason, Database, ImportBatch, ImportFormat, ImportRemoval, MoneyError};

use crate::application::App;
use crate::change::Change;
use crate::dates::format_timestamp;
use crate::i18n::{gettext, ngettext};
use crate::undo::UndoToken;

/// One import, as the Import History lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: u64,
    /// The file's name.
    pub title: String,
    /// When, which format, into which accounts.
    pub subtitle: String,
    /// What it did, and how many of its entries are still there.
    pub counts: String,
    /// Whether some of its entries are still there to remove.
    pub removable: bool,
}

/// The imports `database` has records of, newest first.
pub fn history_entries(database: &Database) -> Vec<HistoryEntry> {
    // One pass over the transactions, not one per record: up to 1 000
    // records of up to 200 000 transactions.
    let mut left: HashMap<u64, usize> = HashMap::new();
    for tx in database.transactions.iter() {
        if let Some(imported) = &tx.provenance.import_batch {
            *left.entry(imported.batch).or_default() += 1;
        }
    }
    let account_name = |id: &u64| database.account(*id).map(|account| account.name.clone());
    database
        .import_batches()
        .iter()
        .rev()
        .map(|batch| {
            let left = left.get(&batch.id).copied().unwrap_or(0);
            let accounts: Vec<String> = batch.accounts.iter().filter_map(account_name).collect();
            let subtitle = [format_timestamp(batch.imported_at), import_format_name(batch.format).to_owned()]
                .into_iter()
                .chain((!accounts.is_empty()).then(|| accounts.join(", ")))
                .collect::<Vec<_>>()
                .join(" · ");
            HistoryEntry {
                id: batch.id,
                title: match batch.file_name.trim() {
                    "" => gettext("Unnamed File"),
                    name => name.to_owned(),
                },
                subtitle,
                counts: counts_text(batch, left),
                removable: left > 0,
            }
        })
        .collect()
}

/// What an import did, and what of it is left.
fn counts_text(batch: &ImportBatch, left: usize) -> String {
    let counts = batch.counts;
    let mut parts = vec![ngettext("{n} new", "{n} new", counts.added).replace("{n}", &counts.added.to_string())];
    // Each text is a literal of its own `ngettext` call, so that xgettext
    // finds it.
    let mut add = |n: u32, text: String| {
        if n > 0 {
            parts.push(text.replace("{n}", &n.to_string()));
        }
    };
    // Translators: what an import did, e.g. "12 new · 3 already there".
    add(counts.known, ngettext("{n} already there", "{n} already there", counts.known));
    add(counts.skipped, ngettext("{n} duplicate left out", "{n} duplicates left out", counts.skipped));
    add(counts.unreadable, ngettext("{n} unreadable", "{n} unreadable", counts.unreadable));
    // Translators: how many entries of an import are still in Kontofux.
    add(count(left), ngettext("{n} still there", "{n} still there", count(left)));
    if left == 0 {
        parts.push(gettext("none left"));
    }
    parts.join(" · ")
}

/// A file format as the Import History names it.
pub fn import_format_name(format: ImportFormat) -> &'static str {
    match format {
        ImportFormat::Camt => "camt",
        ImportFormat::Mt940 => "MT940",
        ImportFormat::Csv => "CSV",
        ImportFormat::Qif => "QIF",
        ImportFormat::Ofx => "OFX",
        ImportFormat::Spreadsheet => "XLSX",
    }
}

/// The heading of the question before an import is removed.
pub fn removal_heading() -> String {
    gettext("Remove Import?")
}

/// What the dialog says when an import can't be removed (a balance would
/// overflow): nothing was changed.
pub fn removal_failed_text() -> String {
    gettext("The import can’t be removed: an account’s balance would be out of range. Nothing was changed.")
}

impl App {
    /// Removes the import `batch` (see the module documentation). What it
    /// did, with the undo of the change unless it changed nothing; `None`
    /// while locked or if there is no record of the import, an error (and
    /// nothing changed) if a balance would overflow.
    pub fn remove_import(&self, batch: u64) -> Option<Result<(ImportRemoval, Option<UndoToken>), MoneyError>> {
        let planned = self.with_database(|db| db.import_removal(batch))??;
        let touched: Vec<u64> = planned.removed.iter().chain(&planned.also_imported).copied().collect();
        let change = |app: &App| app.mutate_with_undo(Change::Ledger.on(touched), |db| db.remove_import(batch));
        let result = match touched_nothing(&planned) {
            true => change(self),
            false => self.with_backup(BackupReason::BeforeImport, change),
        };
        match result? {
            Ok((Some(removal), token)) => {
                let nothing = touched_nothing(&removal) && removal.kept() > 0;
                if nothing {
                    // The record stays as it was too: nothing to undo.
                    self.forget_undo(token);
                }
                Some(Ok((removal, (!nothing).then_some(token))))
            }
            Ok((None, token)) => {
                self.forget_undo(token);
                None
            }
            Err(error) => Some(Err(error)),
        }
    }
}

/// Whether `removal` takes out no transaction and hands none over.
fn touched_nothing(removal: &ImportRemoval) -> bool {
    removal.removed.is_empty() && removal.also_imported.is_empty()
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// What the dialog asks before removing an import that `removal`
/// describes: how many of its entries go, which stay and why, and that
/// what it changed beyond its own entries stays.
pub fn removal_question(removal: &ImportRemoval) -> String {
    let mut sentences = vec![ngettext(
        "{n} entry of this import will be removed.",
        "{n} entries of this import will be removed.",
        count(removal.removed.len()),
    )
    .replace("{n}", &removal.removed.len().to_string())];
    if !removal.changed.is_empty() {
        sentences.push(
            ngettext("{n} entry you changed stays.", "{n} entries you changed stay.", count(removal.changed.len()))
                .replace("{n}", &removal.changed.len().to_string()),
        );
    }
    if !removal.reported_by_bank.is_empty() {
        sentences.push(
            ngettext(
                "{n} entry your bank has reported since stays.",
                "{n} entries your bank has reported since stay.",
                count(removal.reported_by_bank.len()),
            )
            .replace("{n}", &removal.reported_by_bank.len().to_string()),
        );
    }
    if !removal.bank_copy_deleted.is_empty() {
        sentences.push(
            ngettext(
                "{n} entry stays because you deleted a booking of the same amount from your bank, which won’t come back.",
                "{n} entries stay because you deleted bookings of the same amounts from your bank, which won’t come back.",
                count(removal.bank_copy_deleted.len()),
            )
            .replace("{n}", &removal.bank_copy_deleted.len().to_string()),
        );
    }
    if !removal.also_imported.is_empty() {
        sentences.push(
            ngettext(
                "{n} entry a later import holds too stays with that import.",
                "{n} entries a later import holds too stay with that import.",
                count(removal.also_imported.len()),
            )
            .replace("{n}", &removal.also_imported.len().to_string()),
        );
    }
    sentences.push(gettext(
        "Details the import added to other entries and an account balance it took over stay as they are; pending entries its bookings replaced don’t come back, and the removed entries’ matches with payment orders and securities entries are lost.",
    ));
    sentences.join(" ")
}

/// What a removal did, for a toast.
pub fn removal_result_text(removal: &ImportRemoval) -> String {
    let removed = ngettext("{n} entry removed", "{n} entries removed", count(removal.removed.len()))
        .replace("{n}", &removal.removed.len().to_string());
    match removal.kept() {
        0 => removed,
        kept => {
            let kept = ngettext("{n} kept", "{n} kept", count(kept)).replace("{n}", &kept.to_string());
            // Translators: e.g. "12 entries removed · 3 kept".
            crate::i18n::gettext("{removed} · {kept}").replace("{removed}", &removed).replace("{kept}", &kept)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{AccountType, Currency, Date, ImportCounts, Money, Timestamp, Transaction};

    #[test]
    fn the_history_lists_imports_newest_first_with_what_is_left() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let counts = ImportCounts { added: 2, known: 1, skipped: 0, unreadable: 3 };
        let older = db.record_import_batch(Timestamp(0), "umsaetze.csv", ImportFormat::Csv, None, vec![giro], counts);
        let newer =
            db.record_import_batch(Timestamp(60), " ", ImportFormat::Camt, None, vec![giro], ImportCounts::default());
        let entry = Transaction {
            amount: Money::from_minor(-100, Currency::EUR),
            booking_date: Date::new(2026, 5, 1).unwrap(),
            provenance: kontofux_core::TransactionProvenance {
                import_batch: Some(kontofux_core::ImportedIn::new(older)),
                ..Default::default()
            },
            ..Transaction::default()
        };
        db.add_transaction(giro, entry).unwrap();

        let entries = history_entries(&db);
        assert_eq!(entries.iter().map(|e| e.id).collect::<Vec<_>>(), [newer, older]);
        assert_eq!(entries[0].title, "Unnamed File");
        assert!(!entries[0].removable);
        assert!(entries[0].counts.ends_with("none left"), "{}", entries[0].counts);
        let older = &entries[1];
        assert_eq!(older.title, "umsaetze.csv");
        assert!(older.subtitle.ends_with("CSV · Giro"), "{}", older.subtitle);
        assert_eq!(older.counts, "2 new · 1 already there · 3 unreadable · 1 still there");
        assert!(older.removable);
    }

    fn removal(removed: usize, changed: usize, reported: usize) -> ImportRemoval {
        let ids = |n: usize, from: u64| (from..).take(n).collect();
        ImportRemoval {
            removed: ids(removed, 1),
            changed: ids(changed, 100),
            reported_by_bank: ids(reported, 200),
            also_imported: Vec::new(),
            bank_copy_deleted: Vec::new(),
        }
    }

    #[test]
    fn the_dialog_always_asks_and_says_what_stays() {
        const REST: &str =
            "Details the import added to other entries and an account balance it took over stay as they are; pending entries its bookings replaced don’t come back, and the removed entries’ matches with payment orders and securities entries are lost.";
        assert_eq!(removal_question(&removal(3, 0, 0)), format!("3 entries of this import will be removed. {REST}"));
        assert_eq!(
            removal_question(&removal(3, 1, 0)),
            format!("3 entries of this import will be removed. 1 entry you changed stays. {REST}")
        );
        let handed_over = ImportRemoval { also_imported: vec![7], ..removal(2, 0, 0) };
        assert!(removal_question(&handed_over).contains("1 entry a later import holds too stays with that import."));
        let copy_deleted = ImportRemoval { bank_copy_deleted: vec![7], ..removal(2, 0, 0) };
        assert!(removal_question(&copy_deleted).contains(
            "1 entry stays because you deleted a booking of the same amount from your bank, which won’t come back."
        ));
        assert_eq!(
            removal_question(&removal(1, 2, 2)),
            format!(
                "1 entry of this import will be removed. 2 entries you changed stay. \
                 2 entries your bank has reported since stay. {REST}"
            )
        );
    }

    #[test]
    fn the_result_counts_what_went_and_what_stayed() {
        assert_eq!(removal_result_text(&removal(3, 0, 0)), "3 entries removed");
        assert_eq!(removal_result_text(&removal(1, 1, 1)), "1 entry removed · 2 kept");
    }
}
