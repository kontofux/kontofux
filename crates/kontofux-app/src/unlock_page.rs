/* unlock_page.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the pages before the database is unlocked check and say (the GNOME
// app's `unlock_page` holds them): why unlocking failed, how strong a new
// password is (only a warning, never a refusal: the key derivation makes
// every guess slow), and whether a new password and its confirmation can
// be used.

use std::path::{Path, PathBuf};

use kontofux_core::DatabaseError;
use zeroize::Zeroizing;

use crate::i18n::gettext;
use crate::message::UserMessage;

/// Why the database could not be unlocked ([`crate::application::App::unlock`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockError {
    WrongPassword,
    EmptyPassword,
    /// A newer version of Kontofux saved it.
    NewerVersion,
    /// The file is damaged; `file` is where it is, to save or report it.
    /// Restoring the backup may help.
    Damaged {
        file: PathBuf,
    },
    /// The file could not be read.
    Unreadable,
    /// Another Kontofux has it open.
    AlreadyOpen,
    Failed,
}

impl UnlockError {
    /// The failure `error` of opening the database at `file`.
    pub fn of(error: &DatabaseError, file: &Path) -> Self {
        match error {
            DatabaseError::WrongPassword => UnlockError::WrongPassword,
            DatabaseError::EmptyPassword => UnlockError::EmptyPassword,
            DatabaseError::UnsupportedVersion(_) => UnlockError::NewerVersion,
            DatabaseError::NotADatabase | DatabaseError::Corrupted(_) => {
                UnlockError::Damaged { file: file.to_path_buf() }
            }
            DatabaseError::Io { .. } => UnlockError::Unreadable,
            DatabaseError::Locked => UnlockError::AlreadyOpen,
            _ => UnlockError::Failed,
        }
    }

    /// The login page's message.
    pub fn message(&self) -> UserMessage {
        UserMessage::text(match self {
            UnlockError::WrongPassword => gettext("Incorrect password. Please try again."),
            UnlockError::EmptyPassword => gettext("Please enter a password."),
            UnlockError::NewerVersion => {
                gettext("This database was saved by a newer version of Kontofux. Please update Kontofux to open it.")
            }
            // Where the file is, to save or report it.
            UnlockError::Damaged { file } => format!(
                "{}\n{}",
                gettext("The database file is damaged and can’t be opened."),
                gettext("The file is “{path}”.").replace("{path}", &file.display().to_string())
            ),
            UnlockError::Unreadable => gettext("The database file could not be read."),
            UnlockError::AlreadyOpen => gettext("The database is already open in another Kontofux window or session."),
            UnlockError::Failed => gettext("The database could not be opened."),
        })
    }

    /// Whether the file is damaged: the login page shows where it is and
    /// offers the backup.
    pub fn is_damaged(&self) -> bool {
        matches!(self, UnlockError::Damaged { .. })
    }
}

/// Why the database could not be created ([`crate::application::App::create`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateError {
    /// Another Kontofux has the file open (it was created meanwhile).
    AlreadyOpen,
    Failed,
}

impl CreateError {
    /// The setup page's message.
    pub fn message(self) -> UserMessage {
        match self {
            CreateError::AlreadyOpen => UnlockError::AlreadyOpen.message(),
            CreateError::Failed => UserMessage::text(gettext("Could not create the database. Please try again.")),
        }
    }
}

/// The login page's message for a failed unlock.
pub fn unlock_error_message(error: &DatabaseError) -> String {
    match error {
        DatabaseError::WrongPassword => gettext("Incorrect password. Please try again."),
        DatabaseError::EmptyPassword => gettext("Please enter a password."),
        DatabaseError::UnsupportedVersion(_) => {
            gettext("This database was saved by a newer version of Kontofux. Please update Kontofux to open it.")
        }
        DatabaseError::NotADatabase | DatabaseError::Corrupted(_) => {
            gettext("The database file is damaged and can’t be opened.")
        }
        DatabaseError::Io { .. } => gettext("The database file could not be read."),
        DatabaseError::Locked => gettext("The database is already open in another Kontofux window or session."),
        _ => gettext("The database could not be opened."),
    }
}

/// How hard a password is to guess, roughly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PasswordStrength {
    /// Shorter than [`MIN_PASSWORD_LEN`] or easy to guess: accepted only
    /// after the user confirmed it.
    Weak,
    Fair,
    Good,
    Strong,
}

/// Passwords shorter than this count as weak.
pub const MIN_PASSWORD_LEN: usize = 8;

/// A simple estimate from length and kinds of characters: the bits a
/// random password of that length from those kinds would have. Overrates
/// words and patterns, so it only warns, it never refuses; the database
/// key derivation (Argon2id) makes every guess slow. The password arrives
/// in wiped memory, as every secret does.
pub fn password_strength(password: &Zeroizing<String>) -> PasswordStrength {
    let length = password.chars().count();
    if length < MIN_PASSWORD_LEN {
        return PasswordStrength::Weak;
    }
    // Each kind of character present widens the alphabet a guesser must
    // try: lower and upper case letters, digits, everything else.
    let kinds = [char::is_lowercase, char::is_uppercase, char::is_numeric, |c: char| !c.is_alphanumeric()];
    let pool: u32 =
        kinds.iter().zip([26, 26, 10, 33]).filter(|(is, _)| password.chars().any(is)).map(|(_, size)| size).sum();
    let bits = length as f64 * f64::from(pool.max(2)).log2();
    match bits {
        bits if bits < 40.0 => PasswordStrength::Weak,
        bits if bits < 60.0 => PasswordStrength::Fair,
        bits if bits < 80.0 => PasswordStrength::Good,
        _ => PasswordStrength::Strong,
    }
}

pub fn strength_text(strength: PasswordStrength) -> String {
    match strength {
        PasswordStrength::Weak => gettext("Weak password"),
        PasswordStrength::Fair => gettext("Fair password"),
        PasswordStrength::Good => gettext("Good password"),
        PasswordStrength::Strong => gettext("Strong password"),
    }
}

/// Why a candidate new password was rejected before it ever reaches
/// `kontofux_core` (creating a database or changing its password).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewPasswordError {
    Empty,
    Mismatch,
}

/// Validates a password chosen on the setup page against its confirmation.
///
/// Deliberately GTK-free (wiped strings in, no widgets) so it can be unit
/// tested without a display; the callers (`perform_setup`, the password
/// change dialog) turn the result into UI feedback.
pub fn validate_new_password(
    password: &Zeroizing<String>,
    confirm: &Zeroizing<String>,
) -> Result<(), NewPasswordError> {
    if password.is_empty() {
        return Err(NewPasswordError::Empty);
    }
    if password != confirm {
        return Err(NewPasswordError::Mismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wiped(text: &str) -> Zeroizing<String> {
        Zeroizing::new(text.to_owned())
    }

    #[test]
    fn unlock_errors_get_distinct_messages() {
        use kontofux_core::{Corruption, FormatVersion, IoAction};

        let wrong = unlock_error_message(&DatabaseError::WrongPassword);
        let damaged = unlock_error_message(&DatabaseError::Corrupted(Corruption::Payload));
        let newer = unlock_error_message(&DatabaseError::UnsupportedVersion(FormatVersion::Schema(99)));
        let unreadable = unlock_error_message(&DatabaseError::Io {
            action: IoAction::Read,
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        });

        let locked = unlock_error_message(&DatabaseError::Locked);

        assert_eq!(wrong, "Incorrect password. Please try again.");
        assert_eq!(unlock_error_message(&DatabaseError::NotADatabase), damaged);
        assert_eq!(unlock_error_message(&DatabaseError::Corrupted(Corruption::Header)), damaged, "not wrong password");
        let all = [&wrong, &damaged, &newer, &unreadable, &locked];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn short_or_simple_passwords_are_weak_and_long_ones_strong() {
        for weak in ["a", "hunter2", "password", "12345678901", "Abc1!"] {
            assert_eq!(password_strength(&wiped(weak)), PasswordStrength::Weak, "{weak}");
        }
        assert_eq!(password_strength(&wiped("Passw0rd!")), PasswordStrength::Fair);
        assert_eq!(password_strength(&wiped("correct horse battery staple")), PasswordStrength::Strong);
        assert!(password_strength(&wiped("Tr0ub4dour&3x!")) >= PasswordStrength::Good);
        // Characters, not bytes: seven umlauts are still short.
        assert_eq!(password_strength(&wiped("äöüäöüä")), PasswordStrength::Weak);
    }

    #[test]
    fn validate_new_password_accepts_matching_non_empty_passwords() {
        assert_eq!(validate_new_password(&wiped("hunter2"), &wiped("hunter2")), Ok(()));
    }

    #[test]
    fn validate_new_password_rejects_empty_password() {
        assert_eq!(validate_new_password(&wiped(""), &wiped("")), Err(NewPasswordError::Empty));
    }

    #[test]
    fn validate_new_password_rejects_empty_password_even_if_confirm_is_also_set() {
        // An empty password should be reported as "empty", not "mismatch",
        // even though technically "" != "something" too.
        assert_eq!(validate_new_password(&wiped(""), &wiped("something")), Err(NewPasswordError::Empty));
    }

    #[test]
    fn validate_new_password_rejects_mismatched_passwords() {
        assert_eq!(validate_new_password(&wiped("hunter2"), &wiped("hunter3")), Err(NewPasswordError::Mismatch));
    }
}
