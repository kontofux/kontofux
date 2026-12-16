/* password_dialog.rs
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

// The outcomes of changing the database's password and what the Change
// Password dialog says about them (see `App::change_password`).

use crate::i18n::{gettext, ngettext};
use crate::message::UserMessage;

/// Why the password was not changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangePasswordError {
    /// The database locked (which closed the dialog).
    Locked,
    /// The current password typed is not the database's.
    WrongPassword,
    Failed,
}

impl ChangePasswordError {
    /// What the dialog says; nothing when the database locked: that closed
    /// the dialog.
    pub fn message(self) -> Option<UserMessage> {
        match self {
            ChangePasswordError::Locked => None,
            ChangePasswordError::WrongPassword => {
                Some(UserMessage::text(gettext("The current password is not correct.")))
            }
            ChangePasswordError::Failed => Some(UserMessage::text(gettext("The password could not be changed."))),
        }
    }
}

/// The password was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordChanged {
    /// The database is saved with the new password; this many backups
    /// (all made before) still open with an earlier one.
    Saved { with_earlier_password: usize },
    /// The save failed: the file still opens with the old password until
    /// a save succeeds.
    NotSavedYet,
}

impl PasswordChanged {
    /// The label of the toast's button that shows the backups (to delete
    /// those with an earlier password), if there are any.
    pub fn backups_label(self) -> Option<String> {
        matches!(self, PasswordChanged::Saved { with_earlier_password } if with_earlier_password > 0)
            .then(|| gettext("_Backups"))
    }

    /// A toast for [`Self::Saved`], an alert for [`Self::NotSavedYet`].
    pub fn message(self) -> UserMessage {
        match self {
            PasswordChanged::Saved { with_earlier_password: 0 } => UserMessage::text(gettext("Password changed")),
            PasswordChanged::Saved { with_earlier_password } => UserMessage::text(
                ngettext(
                    "Password changed. {n} backup still opens with an earlier password.",
                    "Password changed. {n} backups still open with an earlier password.",
                    u32::try_from(with_earlier_password).unwrap_or(u32::MAX),
                )
                .replace("{n}", &with_earlier_password.to_string()),
            ),
            PasswordChanged::NotSavedYet => UserMessage::alert(
                gettext("New Password Not Saved Yet"),
                gettext(
                    "Your database could not be saved, so it still opens with your old password. Kontofux saves it with the new password as soon as saving works again.",
                ),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The toast tells of backups with an earlier password, and offers
    /// them, only when there are some.
    #[test]
    fn the_changed_toast_names_backups_with_an_earlier_password_only_if_there_are() {
        let none = PasswordChanged::Saved { with_earlier_password: 0 };
        assert_eq!(none.message().body, "Password changed");
        assert_eq!(none.backups_label(), None);

        let two = PasswordChanged::Saved { with_earlier_password: 2 };
        assert_eq!(two.message().body, "Password changed. 2 backups still open with an earlier password.");
        assert_eq!(two.backups_label().as_deref(), Some("_Backups"));
        assert_eq!(PasswordChanged::NotSavedYet.backups_label(), None);
    }
}
