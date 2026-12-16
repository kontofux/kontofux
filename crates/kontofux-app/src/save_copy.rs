/* save_copy.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Save a Copy…": a copy of the database file somewhere the user chooses
// (another disk, a USB stick), the same in every app. The command is
// `App::save_copy`; each app lets the user choose the file with its own
// file chooser (the GNOME app through the file portal, so no permission
// beyond that one file).

use kontofux_core::Date;

use crate::i18n::gettext;
use crate::message::{Question, UserMessage};

/// What is said before the user chooses where the copy goes: it holds
/// what the database holds, with its secrets.
pub fn save_copy_question() -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Save a Copy of Your Database?"),
            gettext(
                "The copy opens with your current password, also after you change it, and contains the remembered bank PINs. Keep it somewhere safe.",
            ),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Choose Location…"),
        destructive: false,
    }
}

/// The title of the file chooser.
pub fn save_copy_title() -> String {
    gettext("Save a Copy")
}

/// The file name the chooser suggests for a copy made on `today`.
pub fn copy_file_name(today: Date) -> String {
    format!("Kontofux {today}.kfxdb")
}

/// The toast once the copy is saved.
pub fn copy_saved_message() -> UserMessage {
    UserMessage::text(gettext("Copy saved"))
}

/// Why "Save a Copy" made no copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveCopyError {
    /// The database is locked.
    Locked,
    /// The latest changes could not be saved.
    NotSaved,
    /// The database file was replaced from outside.
    Changed,
    /// The chosen file is in Kontofux's own data folder.
    IntoDataFolder,
    /// The chosen location is not a file on this computer (the file
    /// chooser gave no path).
    NotLocal,
    DiskFull,
    Failed,
}

impl SaveCopyError {
    pub fn message(self) -> UserMessage {
        UserMessage::text(match self {
            SaveCopyError::Locked | SaveCopyError::Failed => gettext("The copy could not be saved."),
            SaveCopyError::NotSaved => gettext("No copy saved: your latest changes could not be saved."),
            SaveCopyError::Changed => gettext("No copy saved: the database file was replaced outside Kontofux."),
            SaveCopyError::IntoDataFolder => {
                gettext("No copy saved: choose a folder outside the one Kontofux keeps its data in.")
            }
            SaveCopyError::NotLocal => {
                gettext("No copy saved: Kontofux can only save the copy to a file on this computer.")
            }
            SaveCopyError::DiskFull => gettext("No copy saved: the disk is full."),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suggested_name_has_the_date_and_the_database_extension() {
        assert_eq!(copy_file_name(Date::new(2026, 12, 16).unwrap()), "Kontofux 2026-12-16.kfxdb");
    }

    #[test]
    fn each_failure_says_something_of_its_own() {
        use SaveCopyError::*;
        let messages = [NotSaved, Changed, IntoDataFolder, NotLocal, DiskFull, Failed].map(|e| e.message().body);
        for (i, a) in messages.iter().enumerate() {
            assert!(messages[i + 1..].iter().all(|b| a != b), "{a}");
        }
        assert_eq!(Locked.message(), Failed.message());
    }

    #[test]
    fn the_question_names_the_password_and_the_pins() {
        let question = save_copy_question();
        assert!(question.message.body.contains("password"));
        assert!(question.message.body.contains("PINs"));
        assert!(!question.destructive);
    }
}
