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

use crate::i18n::gettext;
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
    /// The database is saved with the new password.
    Saved,
    /// The save failed: the file still opens with the old password until
    /// a save succeeds.
    NotSavedYet,
}

impl PasswordChanged {
    /// The label of the toast's button that shows the backups (to delete
    /// those with the old password), for [`Self::Saved`].
    pub fn backups_label(self) -> Option<String> {
        (self == PasswordChanged::Saved).then(|| gettext("_Backups"))
    }

    /// A toast for [`Self::Saved`], an alert for [`Self::NotSavedYet`].
    pub fn message(self) -> UserMessage {
        match self {
            PasswordChanged::Saved => {
                UserMessage::text(gettext("Password changed. Earlier backups still open with the old password."))
            }
            PasswordChanged::NotSavedYet => UserMessage::alert(
                gettext("New Password Not Saved Yet"),
                gettext(
                    "Your database could not be saved, so it still opens with your old password. Kontofux saves it with the new password as soon as saving works again.",
                ),
            ),
        }
    }
}
