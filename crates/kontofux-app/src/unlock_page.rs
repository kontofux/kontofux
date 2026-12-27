/* unlock_page.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the pages before the database is unlocked check and say (the GNOME
// app's `unlock_page` holds them): which page comes first (a missing
// database next to the backups of an earlier one is never mistaken for a
// first start), why unlocking failed, how strong a new password is (only a
// warning, never a refusal: the key derivation makes every guess slow),
// and whether a new password and its confirmation can be used.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use kontofux_core::{Corruption, DatabaseError, IoAction, Leftovers};
use zeroize::Zeroizing;

use crate::data_guard::UnfinishedVersion;
use crate::i18n::gettext;
use crate::message::{Question, UserMessage};

/// The page shown first while the database is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstPage {
    /// Enter the password of the database.
    Login,
    /// The first start: choose the password of a new database.
    Setup,
    /// The database file is missing, but an earlier database left backups
    /// or documents: restore one or start over (see
    /// [`missing_database_message`]), never just a new database.
    Recover(Leftovers),
}

impl FirstPage {
    /// The page for whether the database file `exists` and what is `left`
    /// next to it. When either is unknown (an I/O error) the password
    /// page: it can't destroy anything, and unlocking says what is wrong.
    pub fn of(exists: io::Result<bool>, left: io::Result<Leftovers>) -> FirstPage {
        match (exists, left) {
            (Ok(false), Ok(left)) if left.is_empty() => FirstPage::Setup,
            (Ok(false), Ok(left)) => FirstPage::Recover(left),
            (Ok(true), _) => FirstPage::Login,
            (Err(e), _) | (_, Err(e)) => {
                log::warn!("Could not check for the database file and its backups: {e}");
                FirstPage::Login
            }
        }
    }
}

/// The page [`FirstPage::Recover`] shows: its heading and text.
pub fn missing_database_message() -> UserMessage {
    UserMessage::alert(
        gettext("Your Database Is Missing"),
        gettext(
            "Kontofux found backups or documents of an earlier database, but not the database itself. It may have been moved or deleted.",
        ),
    )
}

/// The button that offers the backups to restore one (see
/// `crate::backups`): on [`FirstPage::Recover`] if a backup was found, and
/// for a damaged database.
pub fn restore_backup_label() -> String {
    gettext("_Restore Backup…")
}

/// The button of [`FirstPage::Recover`] that sets the leftovers aside and
/// creates a new database ([`StartOver`]).
pub fn start_over_label() -> String {
    gettext("_Start Over…")
}

/// Starting over with an empty database next to the leftovers of an
/// earlier one: they are moved into a folder of their own first (see
/// `kontofux_core::set_aside_database_leftovers`), nothing is deleted.
/// Made by [`crate::application::App::plan_start_over`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartOver {
    /// Names the folder.
    pub(crate) at: SystemTime,
}

impl StartOver {
    /// The name of the folder the leftovers are moved into.
    pub fn folder_name(&self) -> String {
        kontofux_core::leftovers_folder_name(self.at)
    }

    /// Asks before starting over.
    pub fn question(&self) -> Question {
        Question {
            message: UserMessage::alert(
                gettext("Start Over With an Empty Database?"),
                gettext("The backups and documents found are moved to the folder “{folder}”. Nothing is deleted.")
                    .replace("{folder}", &self.folder_name()),
            ),
            cancel: gettext("_Cancel"),
            confirm: gettext("_Start Over"),
            destructive: true,
        }
    }
}

/// Why starting over failed ([`crate::application::App::start_over`]);
/// what was moved so far stays moved, and trying again moves the rest
/// into the same folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOverError {
    /// Another Kontofux has the database open.
    AlreadyOpen,
    /// This build doesn't open the user's data (see `data_guard`).
    UnfinishedVersion,
    /// The database file is there again (another Kontofux created it, or
    /// it was put back): unlock it.
    DatabaseFound,
    /// Moving failed.
    Failed,
}

impl StartOverError {
    pub fn message(self) -> UserMessage {
        UserMessage::text(match self {
            StartOverError::AlreadyOpen => return UnlockError::AlreadyOpen.message(),
            StartOverError::UnfinishedVersion => UnfinishedVersion::text(),
            StartOverError::DatabaseFound => {
                gettext("The database file is there again. Enter your password to open it.")
            }
            StartOverError::Failed => {
                gettext("The backups and documents could not be moved aside. Nothing was deleted.")
            }
        })
    }
}

/// What unlocking does while the password page waits (see
/// [`crate::application::App::unlock`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlockStage {
    Unlocking,
    /// The database was written by an older Kontofux: it is converted
    /// (once, and the old file is kept).
    Converting,
}

impl UnlockStage {
    /// The busy password button's label.
    pub fn label(self) -> String {
        match self {
            UnlockStage::Unlocking => gettext("Unlocking…"),
            UnlockStage::Converting => gettext("Converting Database…"),
        }
    }
}

/// The database was converted from an older format when it was unlocked;
/// told once, after the session started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The schema version it was written with.
    pub from_schema: u32,
    /// The old file, kept: its name (it is next to the database).
    pub original: String,
}

impl Converted {
    pub fn message(&self) -> UserMessage {
        UserMessage::alert(
            gettext("Database Converted"),
            gettext(
                "Kontofux converted your database for this version. The old file is kept as “{file}”; earlier versions of Kontofux can still open it.",
            )
            .replace("{file}", &self.original),
        )
    }
}

/// Why the database could not be unlocked ([`crate::application::App::unlock`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockError {
    WrongPassword,
    EmptyPassword,
    /// This build doesn't open the user's data, and didn't touch the file
    /// (see `data_guard`).
    UnfinishedVersion,
    /// A newer version of Kontofux saved it.
    NewerVersion,
    /// The file is damaged; `file` is where it is, to save or report it.
    /// Restoring the backup may help.
    Damaged {
        file: PathBuf,
    },
    /// The file decrypted with the password, but this version of Kontofux
    /// can't read what is in it (it decodes to nothing it knows): not
    /// damaged on disk, so no backup is offered, and the file is left
    /// alone.
    Unsupported,
    /// The file could not be read.
    Unreadable,
    /// Kontofux can't write to the data folder `folder` (read-only, or
    /// its lock file belongs to another user): the lock that keeps a
    /// second Kontofux away can't be taken, and no change could be saved.
    ReadOnly {
        folder: PathBuf,
    },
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
            // Raised only after the content was authenticated: what is
            // in it is what was written.
            DatabaseError::Corrupted(Corruption::Encoding | Corruption::UnknownSchema(_)) => UnlockError::Unsupported,
            DatabaseError::NotADatabase | DatabaseError::Corrupted(_) => {
                UnlockError::Damaged { file: file.to_path_buf() }
            }
            DatabaseError::Io { action: IoAction::Lock, source }
                if matches!(source.kind(), io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied) =>
            {
                UnlockError::ReadOnly { folder: file.parent().unwrap_or(file).to_path_buf() }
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
            UnlockError::UnfinishedVersion => UnfinishedVersion::text(),
            UnlockError::NewerVersion => {
                gettext("This database was saved by a newer version of Kontofux. Please update Kontofux to open it.")
            }
            // Where the file is, to save or report it.
            UnlockError::Damaged { file } => format!(
                "{}\n{}",
                gettext("The database file is damaged and can’t be opened."),
                gettext("The file is “{path}”.").replace("{path}", &file.display().to_string())
            ),
            UnlockError::Unsupported => gettext(
                "This version of Kontofux can’t read your database. The file was not changed. Please report this problem.",
            ),
            UnlockError::Unreadable => gettext("The database file could not be read."),
            UnlockError::ReadOnly { folder } => {
                gettext("Kontofux can’t write to the data folder “{path}”, so it can’t open the database.")
                    .replace("{path}", &folder.display().to_string())
            }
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
    /// This build doesn't make a database for the user's data (see
    /// `data_guard`).
    UnfinishedVersion,
    /// Another Kontofux has the file open (it was created meanwhile).
    AlreadyOpen,
    /// Backups or documents of an earlier database appeared next to the
    /// missing file meanwhile: the first page is decided again ([`FirstPage::Recover`]).
    LeftoversFound,
    Failed,
}

impl CreateError {
    /// The setup page's message.
    pub fn message(self) -> UserMessage {
        match self {
            CreateError::UnfinishedVersion => UnlockError::UnfinishedVersion.message(),
            CreateError::AlreadyOpen => UnlockError::AlreadyOpen.message(),
            CreateError::LeftoversFound => UserMessage::text(gettext(
                "Kontofux found backups or documents of an earlier database, so it did not create a new one.",
            )),
            CreateError::Failed => UserMessage::text(gettext("Could not create the database. Please try again.")),
        }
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

/// Whether `password` may be used only after the user answered
/// [`weak_password_warning`] (`confirmed`): a weak one is never refused,
/// only asked about.
pub fn needs_weak_confirmation(password: &Zeroizing<String>, confirmed: bool) -> bool {
    !confirmed && password_strength(password) == PasswordStrength::Weak
}

/// Asks whether to use a weak password anyway (creating the database or
/// changing its password); choosing another is the default.
pub fn weak_password_warning() -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Use a Weak Password?"),
            gettext(
                "This password is easy to guess. Everything in Kontofux, including remembered bank PINs, is only as safe as it. A good password has at least {n} characters; several unrelated words make one that is easy to remember.",
            )
            .replace("{n}", &MIN_PASSWORD_LEN.to_string()),
        ),
        cancel: gettext("_Choose Another"),
        confirm: gettext("_Use Anyway"),
        destructive: true,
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
        use kontofux_core::{Corruption, FormatVersion};

        let file = Path::new("database.kfxdb");
        let message = |error: &DatabaseError| UnlockError::of(error, file).message().body;
        let wrong = message(&DatabaseError::WrongPassword);
        let damaged = message(&DatabaseError::Corrupted(Corruption::Payload));
        let newer = message(&DatabaseError::UnsupportedVersion(FormatVersion::Schema(99)));
        let unreadable = message(&DatabaseError::Io {
            action: IoAction::Read,
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        });

        let locked = message(&DatabaseError::Locked);
        let lock_error = |kind| DatabaseError::Io { action: IoAction::Lock, source: std::io::Error::from(kind) };
        let read_only = message(&lock_error(std::io::ErrorKind::ReadOnlyFilesystem));
        let unsupported = message(&DatabaseError::Corrupted(Corruption::Encoding));

        assert_eq!(wrong, "Incorrect password. Please try again.");
        assert_eq!(message(&DatabaseError::NotADatabase), damaged);
        assert_eq!(
            UnlockError::of(&DatabaseError::Corrupted(Corruption::Header), file),
            UnlockError::Damaged { file: file.into() },
            "not wrong password"
        );
        assert_eq!(damaged, "The database file is damaged and can’t be opened.\nThe file is “database.kfxdb”.");
        assert_eq!(CreateError::AlreadyOpen.message().body, locked);
        assert_eq!(
            unsupported,
            "This version of Kontofux can’t read your database. The file was not changed. Please report this problem."
        );
        let in_folder = Path::new("data").join("database.kfxdb");
        assert_eq!(
            UnlockError::of(&lock_error(std::io::ErrorKind::PermissionDenied), &in_folder),
            UnlockError::ReadOnly { folder: "data".into() },
            "a folder Kontofux may not write to"
        );
        assert_eq!(
            UnlockError::of(&lock_error(std::io::ErrorKind::Other), file),
            UnlockError::Unreadable,
            "only a read-only folder"
        );
        assert_eq!(
            UnlockError::of(&lock_error(std::io::ErrorKind::ReadOnlyFilesystem), &in_folder).message().body,
            "Kontofux can’t write to the data folder “data”, so it can’t open the database."
        );
        assert!(!UnlockError::ReadOnly { folder: "data".into() }.is_damaged());
        let all = [&wrong, &damaged, &newer, &unreadable, &locked, &unsupported, &read_only];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn the_first_page_never_offers_a_new_database_next_to_leftovers() {
        let nothing = Leftovers::default();
        let documents = Leftovers { attachments: 2, ..Leftovers::default() };
        let failed = || io::Error::from(io::ErrorKind::PermissionDenied);

        assert_eq!(FirstPage::of(Ok(false), Ok(nothing)), FirstPage::Setup);
        assert_eq!(FirstPage::of(Ok(false), Ok(documents)), FirstPage::Recover(documents));
        assert_eq!(FirstPage::of(Ok(true), Ok(nothing)), FirstPage::Login);
        assert_eq!(FirstPage::of(Ok(true), Ok(documents)), FirstPage::Login, "backups next to a database");
        assert_eq!(FirstPage::of(Ok(true), Err(failed())), FirstPage::Login);
        assert_eq!(FirstPage::of(Err(failed()), Ok(nothing)), FirstPage::Login, "unknown: nothing destroyed");
        assert_eq!(FirstPage::of(Ok(false), Err(failed())), FirstPage::Login);
    }

    #[test]
    fn starting_over_names_the_folder_and_destroys_nothing_without_asking() {
        let start_over = StartOver { at: SystemTime::UNIX_EPOCH };

        let question = start_over.question();

        assert_eq!(start_over.folder_name(), "orphaned-1970-01-01T000000Z");
        assert_eq!(question.message.heading.as_deref(), Some("Start Over With an Empty Database?"));
        assert_eq!(
            question.message.body,
            "The backups and documents found are moved to the folder “orphaned-1970-01-01T000000Z”. Nothing is deleted."
        );
        assert_eq!((question.cancel.as_str(), question.confirm.as_str()), ("_Cancel", "_Start Over"));
        assert!(question.destructive);
        assert_eq!(missing_database_message().heading.as_deref(), Some("Your Database Is Missing"));
    }

    #[test]
    fn a_conversion_names_the_kept_file() {
        assert_eq!(UnlockStage::Converting.label(), "Converting Database…");
        assert_eq!(UnlockStage::Unlocking.label(), "Unlocking…");
        let message = Converted { from_schema: 1, original: "database.kfxdb.v1.bak".into() }.message();
        assert_eq!(message.heading.as_deref(), Some("Database Converted"));
        assert!(message.body.contains("kept as “database.kfxdb.v1.bak”"), "{}", message.body);
    }

    /// What decrypted fine but can't be read is no damage: restoring a
    /// backup would not help and could lose the newer data.
    #[test]
    fn content_that_decrypts_but_cannot_be_read_is_unsupported_not_damaged() {
        use kontofux_core::{Corruption, FormatVersion};

        let file = Path::new("database.kfxdb");
        let unlock_error = |corruption| UnlockError::of(&DatabaseError::Corrupted(corruption), file);
        for corruption in [Corruption::Encoding, Corruption::UnknownSchema(0)] {
            assert_eq!(unlock_error(corruption), UnlockError::Unsupported, "{corruption:?}");
            assert!(!unlock_error(corruption).is_damaged());
        }
        for corruption in [Corruption::Truncated, Corruption::Header, Corruption::KdfParameters, Corruption::Payload] {
            assert!(unlock_error(corruption).is_damaged(), "{corruption:?}");
        }
        assert_eq!(
            UnlockError::of(&DatabaseError::UnsupportedVersion(FormatVersion::Schema(9)), file),
            UnlockError::NewerVersion
        );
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
    fn only_a_weak_password_is_asked_about_and_only_until_confirmed() {
        for (password, confirmed, asks) in [
            ("hunter2", false, true),
            ("hunter2", true, false),
            ("Passw0rd!", false, false),
            ("correct horse battery staple", false, false),
            ("correct horse battery staple", true, false),
        ] {
            assert_eq!(needs_weak_confirmation(&wiped(password), confirmed), asks, "{password} {confirmed}");
        }
    }

    #[test]
    fn the_weak_password_warning_says_why_and_defaults_to_another_password() {
        let warning = weak_password_warning();

        assert_eq!(warning.message.heading.as_deref(), Some("Use a Weak Password?"));
        assert!(warning.message.body.contains("including remembered bank PINs"), "{}", warning.message.body);
        assert!(warning.message.body.contains("at least 8 characters"), "{}", warning.message.body);
        assert_eq!((warning.cancel.as_str(), warning.confirm.as_str()), ("_Choose Another", "_Use Anyway"));
        assert!(warning.destructive);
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
