/* account_groups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the account sidebar does to groups: the commands of `App` behind
// its "+" menu, the groups' menus and the "Edit Group" dialog, and their
// texts. (The GNOME app's `accounts` and `edit_group_dialog` show them.)

use kontofux_core::{ArrangeError, GroupNameError};

use crate::application::App;
use crate::change::Change;
use crate::i18n::gettext;
use crate::undo::UndoToken;

/// A change made, to be told with the offer to undo it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undoable {
    /// What happened, for a toast.
    pub message: String,
    pub undo: UndoToken,
}

/// What the dialog for a new or an existing group gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupDraft {
    pub name: String,
    /// Whether the account list shows the total of its accounts.
    pub show_total: bool,
}

impl App {
    /// Adds an empty group after the others; its id. `None` while locked.
    pub fn add_group(&self, draft: &GroupDraft) -> Option<Result<u64, GroupNameError>> {
        self.try_mutate(Change::Sidebar, |db| {
            let id = db.add_group(&draft.name)?;
            db.set_group_show_total(id, draft.show_total);
            Ok(id)
        })
    }

    /// Gives the group `id` the name and the setting of `draft`. `None`
    /// while locked.
    pub fn edit_group(&self, id: u64, draft: &GroupDraft) -> Option<Result<(), GroupNameError>> {
        let renamed = self.with_database(|db| db.group(id).is_some_and(|group| group.name != draft.name.trim()))?;
        // Other views name an account's group.
        let change = if renamed { Change::Ledger } else { Change::Sidebar };
        self.try_mutate(change, |db| {
            db.rename_group(id, &draft.name)?;
            db.set_group_show_total(id, draft.show_total);
            Ok(())
        })
    }

    /// Sets whether the account list shows the total of the group `id`.
    pub fn set_group_show_total(&self, id: u64, show_total: bool) {
        self.mutate(Change::Sidebar, |db| db.set_group_show_total(id, show_total));
    }

    /// Deletes the group `id`, which must have no accounts (any more).
    /// `None` while locked.
    pub fn delete_empty_group(&self, id: u64) -> Option<Result<Undoable, ArrangeError>> {
        let name = self.with_database(|db| db.group(id).map(|group| group.name.clone()))?.unwrap_or_default();
        let deleted = self.mutate_with_undo(Change::Sidebar, |db| db.remove_empty_group(id))?;
        Some(
            deleted
                .map(|((), undo)| Undoable { message: gettext("“{name}” deleted").replace("{name}", &name), undo }),
        )
    }
}

/// Why a group's name was refused, for the dialog it was entered in.
pub fn group_name_error_text(error: GroupNameError) -> String {
    match error {
        GroupNameError::Taken => gettext("A group with this name already exists."),
        GroupNameError::Empty => gettext("Please enter a group name."),
        GroupNameError::UnknownGroup => gettext("This group no longer exists."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refused_name_is_explained_differently() {
        let texts =
            [GroupNameError::Taken, GroupNameError::Empty, GroupNameError::UnknownGroup].map(group_name_error_text);
        assert_eq!(texts[0], "A group with this name already exists.");
        assert_eq!(texts[1], "Please enter a group name.");
        assert!(!texts[..2].contains(&texts[2]));
    }
}
