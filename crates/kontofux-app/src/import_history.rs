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
// (`kontofux_core::ImportRemoval`). The dialog asks first, with
// `removal_question`, if any stay.

use kontofux_core::{BackupReason, ImportRemoval, MoneyError};

use crate::application::App;
use crate::change::Change;
use crate::i18n::ngettext;
use crate::undo::UndoToken;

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

/// What the dialog says before removing an import that `removal` describes,
/// if some of its entries stay; `None` if all go (nothing to ask).
pub fn removal_question(removal: &ImportRemoval) -> Option<String> {
    if removal.kept() == 0 {
        return None;
    }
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
    Some(sentences.join(" "))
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

    fn removal(removed: usize, changed: usize, reported: usize) -> ImportRemoval {
        let ids = |n: usize, from: u64| (from..).take(n).collect();
        ImportRemoval {
            removed: ids(removed, 1),
            changed: ids(changed, 100),
            reported_by_bank: ids(reported, 200),
            also_imported: Vec::new(),
        }
    }

    #[test]
    fn the_dialog_asks_only_if_entries_stay_and_says_which() {
        assert_eq!(removal_question(&removal(3, 0, 0)), None);
        assert_eq!(
            removal_question(&removal(3, 1, 0)).as_deref(),
            Some("3 entries of this import will be removed. 1 entry you changed stays.")
        );
        let handed_over = ImportRemoval { also_imported: vec![7], ..removal(2, 0, 0) };
        assert_eq!(
            removal_question(&handed_over).as_deref(),
            Some("2 entries of this import will be removed. 1 entry a later import holds too stays with that import.")
        );
        assert_eq!(
            removal_question(&removal(1, 2, 2)).as_deref(),
            Some(
                "1 entry of this import will be removed. 2 entries you changed stay. \
                 2 entries your bank has reported since stay."
            )
        );
    }

    #[test]
    fn the_result_counts_what_went_and_what_stayed() {
        assert_eq!(removal_result_text(&removal(3, 0, 0)), "3 entries removed");
        assert_eq!(removal_result_text(&removal(1, 1, 1)), "1 entry removed · 2 kept");
    }
}
