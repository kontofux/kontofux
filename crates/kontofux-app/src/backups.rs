/* backups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the backups of the database look like to the user, the same in
// every app: the policy the settings stand for, the rows of the backup list,
// and what restoring, deleting and backing up ask and say. The commands
// are `App`'s (application/backups.rs); the GNOME app's
// `backups_page` shows them.

use std::time::{SystemTime, UNIX_EPOCH};

use kontofux_core::{
    BackupEntry, BackupId, BackupInterval, BackupKind, BackupPolicy, BackupReason, BackupSettings, Database, Date,
    DecimalSeparator, PasswordEra, Timestamp,
};

use crate::i18n::{gettext, ngettext};
use crate::message::{Question, UserMessage};

/// What the backup settings ask of the database file: the automatic
/// backups, and the free-space check before every backup.
pub fn policy(settings: BackupSettings) -> BackupPolicy {
    BackupPolicy {
        automatic: settings.automatic,
        interval: settings.interval.min_gap(),
        keep: usize::from(settings.keep),
        available_space: kontofux_platform::disk::available_space,
    }
}

/// The dropdown entry for `interval`.
pub fn interval_label(interval: BackupInterval) -> String {
    match interval {
        BackupInterval::Daily => gettext("Every Day"),
        BackupInterval::Weekly => gettext("Every Week"),
    }
}

/// Why a backup is there, as its row says.
pub fn kind_label(kind: BackupKind) -> String {
    match kind {
        BackupKind::Made(reason) => match reason {
            BackupReason::Daily => gettext("Automatic"),
            BackupReason::Manual => gettext("Made by you"),
            BackupReason::BeforeImport => gettext("Before an import"),
            BackupReason::BeforeAccountDeletion => gettext("Before deleting an account"),
            BackupReason::BeforeCategoryDeletion => gettext("Before deleting a category"),
            BackupReason::BeforePasswordChange => gettext("Before a password change"),
            BackupReason::BeforeRestore => gettext("Before a restore"),
            BackupReason::SetAside => gettext("Damaged file, set aside"),
            BackupReason::Replaced => gettext("Replaced by another program"),
        },
        BackupKind::Previous => gettext("Start of the last session"),
        BackupKind::Original { .. } => gettext("Before the database was converted"),
        BackupKind::Damaged => gettext("Damaged file"),
        BackupKind::Unknown => gettext("Unknown file"),
    }
}

/// `bytes` for people, e.g. "12.3 MB" (decimal units, one decimal place
/// from 10 kB on), with `separator` for the decimals.
pub fn format_size(bytes: u64, separator: DecimalSeparator) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    let Some(&(size, unit)) = UNITS.iter().find(|(size, _)| bytes >= *size) else {
        // Translators: a size in bytes, e.g. "512 bytes".
        return ngettext("{n} byte", "{n} bytes", u32::try_from(bytes).unwrap_or(u32::MAX))
            .replace("{n}", &bytes.to_string());
    };
    // Tenths, rounded half up, without floating point.
    let tenths = (u128::from(bytes) * 10 + u128::from(size) / 2) / u128::from(size);
    let number = format!("{}{}{}", tenths / 10, separator.as_char(), tenths % 10);
    // Translators: a size, e.g. "12.3 MB"; {unit} is kB, MB or GB.
    gettext("{number} {unit}").replace("{number}", &number).replace("{unit}", unit)
}

/// A backup's time, as its row shows it: the local date and time.
pub fn format_made(made: SystemTime) -> String {
    let seconds = made.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    crate::dates::format_timestamp(Timestamp(i64::try_from(seconds).unwrap_or(i64::MAX)))
}

/// One row of the backup list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRow {
    pub id: BackupId,
    /// When its content was the database.
    pub made: SystemTime,
    /// When it was made, for people.
    pub title: String,
    /// Why, how big, and whether it has an earlier password.
    pub subtitle: String,
    pub password: PasswordEra,
    /// Whether it is a database file that can be offered for restoring
    /// (whether it decrypts is checked then).
    pub restorable: bool,
}

/// The backups, as the list shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupList {
    /// Newest first.
    pub rows: Vec<BackupRow>,
    /// "{n} backups, {size}"; "No backups" without any.
    pub summary: String,
    /// How many open with an earlier password (offered for deletion).
    pub with_earlier_password: usize,
}

impl BackupList {
    /// The list of `entries` (newest first), sizes written with `separator`.
    pub fn of(entries: &[BackupEntry], separator: DecimalSeparator) -> Self {
        let rows = entries
            .iter()
            .map(|entry| {
                let mut parts = vec![kind_label(entry.kind), format_size(entry.size, separator)];
                if entry.password == PasswordEra::Earlier {
                    parts.push(gettext("Earlier password"));
                }
                BackupRow {
                    id: entry.id.clone(),
                    made: entry.made,
                    title: format_made(entry.made),
                    // Translators: separates the parts of a backup's
                    // description (why it was made, its size, …).
                    subtitle: parts.join(&gettext(" · ")),
                    password: entry.password,
                    restorable: entry.is_database,
                }
            })
            .collect();
        let total: u64 = entries.iter().map(|entry| entry.size).sum();
        let count = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let summary = if entries.is_empty() {
            gettext("No backups")
        } else {
            ngettext("{n} backup, {size}", "{n} backups, {size}", count)
                .replace("{n}", &entries.len().to_string())
                .replace("{size}", &format_size(total, separator))
        };
        let with_earlier_password = entries.iter().filter(|entry| entry.password == PasswordEra::Earlier).count();
        BackupList { rows, summary, with_earlier_password }
    }
}

/// Asks before a backup is deleted.
pub fn delete_question() -> Question {
    Question {
        message: UserMessage::alert(gettext("Delete This Backup?"), gettext("It can’t be restored afterwards.")),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Delete"),
        destructive: true,
    }
}

/// Asks before the `count` backups with an earlier password are deleted.
pub fn delete_earlier_question(count: usize) -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Delete Backups With an Earlier Password?"),
            ngettext(
                "{n} backup opens with a password your database had before, and holds the bank PINs remembered then. Delete it if someone else may know that password. It can’t be restored afterwards.",
                "{n} backups open with a password your database had before, and hold the bank PINs remembered then. Delete them if someone else may know that password. They can’t be restored afterwards.",
                u32::try_from(count).unwrap_or(u32::MAX),
            )
            .replace("{n}", &count.to_string()),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Delete"),
        destructive: true,
    }
}

/// Asks for the password a backup was made with (an earlier one, or any
/// while the database is locked); the shell adds a password entry.
pub fn password_question() -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Password of the Backup"),
            gettext("Enter the password this backup was made with."),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Continue"),
        destructive: false,
    }
}

/// What a backup that decrypted holds, for the question before it is
/// restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreSummary {
    pub made: SystemTime,
    pub accounts: usize,
    pub transactions: usize,
    /// The newest booking date of its transactions.
    pub newest_booking: Option<Date>,
    /// Payment orders not finished in it: they become "outcome unknown".
    pub unfinished_orders: usize,
    /// It opens with another password than the database (or the database
    /// is locked, so it is not known).
    pub other_password: bool,
}

impl RestoreSummary {
    /// The summary of the backup's `database`, made at `made`.
    pub fn of(database: &Database, made: SystemTime, other_password: bool) -> Self {
        RestoreSummary {
            made,
            accounts: database.account_groups.iter().map(|group| group.accounts.len()).sum(),
            transactions: database.transactions.len(),
            newest_booking: database.transactions.iter().map(|transaction| transaction.booking_date).max(),
            unfinished_orders: database.payment_orders().filter(|order| !order.state().is_final()).count(),
            other_password,
        }
    }

    /// Asks before the backup replaces the database.
    pub fn question(&self) -> Question {
        let accounts = ngettext("{n} account", "{n} accounts", saturating_u32(self.accounts))
            .replace("{n}", &self.accounts.to_string());
        let contents = match self.newest_booking {
            Some(newest) => ngettext(
                "{accounts}, {n} transaction, the newest booked on {date}.",
                "{accounts}, {n} transactions, the newest booked on {date}.",
                saturating_u32(self.transactions),
            )
            .replace("{n}", &self.transactions.to_string())
            .replace("{date}", &crate::dates::format_date(newest)),
            None => gettext("{accounts}, no transactions."),
        }
        .replace("{accounts}", &accounts);
        let mut body = vec![
            contents,
            gettext(
                "Changes made after that are replaced. Your current data is kept as a backup first, so you can go back.",
            ),
        ];
        if self.other_password {
            body.push(gettext(
                "The restored database opens with the password it had then and has the bank PINs remembered then.",
            ));
        }
        if self.unfinished_orders > 0 {
            body.push(
                ngettext(
                    "{n} payment order in it was not finished. Its outcome is marked as unknown and it is never sent again: check it with your bank.",
                    "{n} payment orders in it were not finished. Their outcome is marked as unknown and they are never sent again: check them with your bank.",
                    saturating_u32(self.unfinished_orders),
                )
                .replace("{n}", &self.unfinished_orders.to_string()),
            );
        }
        body.push(gettext("The next synchronization fetches the bookings since then."));
        Question {
            message: UserMessage::alert(
                gettext("Restore the Backup of {date}?").replace("{date}", &format_made(self.made)),
                body.join("\n\n"),
            ),
            cancel: gettext("_Cancel"),
            confirm: gettext("_Restore"),
            destructive: false,
        }
    }
}

fn saturating_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A backup was restored and its session started: what the user is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoredBackup {
    /// The database the restore replaced, to undo it.
    pub before_restore: Option<BackupId>,
    /// Payment orders that were not finished in the backup and now have
    /// an unknown outcome.
    pub unfinished_orders: usize,
    /// Documents of the backup whose files are missing.
    pub missing_documents: usize,
}

impl RestoredBackup {
    /// The toast: "Backup restored" (offering to undo it), and the missing
    /// documents.
    pub fn message(&self) -> UserMessage {
        let mut text = gettext("Backup restored");
        if self.missing_documents > 0 {
            text = ngettext(
                "Backup restored; {n} of its documents is missing",
                "Backup restored; {n} of its documents are missing",
                saturating_u32(self.missing_documents),
            )
            .replace("{n}", &self.missing_documents.to_string());
        }
        UserMessage::text(text)
    }

    /// The label of the toast's button that undoes the restore.
    pub fn undo_label() -> String {
        gettext("_Undo")
    }

    /// The alert about the unfinished payment orders, if there were any.
    pub fn orders_message(&self) -> Option<UserMessage> {
        (self.unfinished_orders > 0).then(|| {
            UserMessage::alert(
                gettext("Payment Outcome Unknown"),
                ngettext(
                    "A payment order of the restored backup was not finished. It may have been sent after the backup was made, so it is never sent again: check your account to see whether the bank executed it.",
                    "{n} payment orders of the restored backup were not finished. They may have been sent after the backup was made, so they are never sent again: check your account to see whether the bank executed them.",
                    saturating_u32(self.unfinished_orders),
                )
                .replace("{n}", &self.unfinished_orders.to_string()),
            )
        })
    }
}

/// Why a backup was not restored. The database is unchanged in each case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreError {
    /// It opens only with its own password: ask for it and try again.
    NeedsPassword,
    WrongPassword,
    /// It doesn't decrypt or decode: it can't be restored.
    Damaged,
    /// A newer Kontofux wrote it.
    NewerVersion,
    /// A bank operation holds the database.
    BankBusy,
    /// The latest changes could not be saved first.
    NotSaved,
    /// Something else needs the database right now (a password change).
    Busy,
    /// Another Kontofux has the database open.
    AlreadyOpen,
    /// Reading or writing failed.
    Failed,
}

impl RestoreError {
    /// An alert: "Backup Not Restored" and why.
    pub fn message(self) -> UserMessage {
        let body = match self {
            RestoreError::NeedsPassword => gettext("Enter the password this backup was made with."),
            RestoreError::WrongPassword => gettext("This is not the password of the backup."),
            RestoreError::Damaged => gettext("The backup is damaged and can’t be restored."),
            RestoreError::NewerVersion => {
                gettext("The backup was made by a newer version of Kontofux. Please update Kontofux to restore it.")
            }
            RestoreError::BankBusy => gettext("Restore the backup when the bank operation has finished."),
            RestoreError::NotSaved => {
                gettext("Your latest changes could not be saved, so the backup was not restored.")
            }
            RestoreError::Busy => gettext("Kontofux is busy. Please try again in a moment."),
            RestoreError::AlreadyOpen => gettext("The database is already open in another Kontofux window or session."),
            RestoreError::Failed => gettext("The backup could not be restored. Your database was not changed."),
        };
        UserMessage::alert(gettext("Backup Not Restored"), body)
    }
}

/// Why "Back Up Now" made no backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupNowError {
    /// The database is locked.
    Locked,
    /// The latest changes could not be saved.
    NotSaved,
    /// The disk is almost full.
    NoSpace,
    Failed,
}

impl BackupNowError {
    pub fn message(self) -> UserMessage {
        UserMessage::text(match self {
            BackupNowError::Locked | BackupNowError::Failed => gettext("The backup could not be made."),
            BackupNowError::NotSaved => gettext("No backup made: your latest changes could not be saved."),
            BackupNowError::NoSpace => no_space_text(),
        })
    }
}

/// A backup was skipped for lack of space.
pub(crate) fn no_space_text() -> String {
    gettext("No backup made: the disk is almost full.")
}

/// The toast after "Back Up Now".
pub fn backed_up_message() -> UserMessage {
    UserMessage::text(gettext("Backup made"))
}

/// Why the backups could not be listed or deleted.
pub fn list_failed_message() -> UserMessage {
    UserMessage::text(gettext("The backups could not be read."))
}

pub fn delete_failed_message() -> UserMessage {
    UserMessage::text(gettext("The backup could not be deleted."))
}

/// The toast after the backups with an earlier password were deleted.
pub fn deleted_earlier_message(count: usize) -> UserMessage {
    UserMessage::text(
        ngettext("{n} backup deleted", "{n} backups deleted", saturating_u32(count)).replace("{n}", &count.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sizes_are_written_in_decimal_units_with_one_decimal() {
        let comma = DecimalSeparator::Comma;
        assert_eq!(format_size(0, comma), "0 bytes");
        assert_eq!(format_size(1, comma), "1 byte");
        assert_eq!(format_size(999, comma), "999 bytes");
        assert_eq!(format_size(1_000, comma), "1,0 kB");
        assert_eq!(format_size(12_345_678, comma), "12,3 MB");
        assert_eq!(format_size(12_350_000, DecimalSeparator::Period), "12.4 MB", "half up");
        assert_eq!(format_size(999_999_999, comma), "1000,0 MB");
        assert_eq!(format_size(u64::MAX, comma), "18446744073,7 GB");
    }

    #[test]
    fn the_policy_follows_the_settings() {
        let settings = BackupSettings { automatic: false, interval: BackupInterval::Weekly, keep: 7 };
        let policy = policy(settings);
        assert!(!policy.automatic);
        assert_eq!(policy.interval, BackupInterval::Weekly.min_gap());
        assert_eq!(policy.keep, 7);
    }

    fn summary() -> RestoreSummary {
        RestoreSummary {
            made: UNIX_EPOCH + Duration::from_secs(1_797_411_907),
            accounts: 2,
            transactions: 1,
            newest_booking: Date::new(2026, 12, 15),
            unfinished_orders: 0,
            other_password: false,
        }
    }

    /// The question names what the backup holds and adds the password
    /// and the payment orders only when they matter.
    #[test]
    fn the_restore_question_says_what_changes() {
        let plain = summary().question();
        assert_eq!(plain.confirm, "_Restore");
        assert!(!plain.destructive);
        let body = &plain.message.body;
        assert!(body.starts_with("2 accounts, 1 transaction, the newest booked on 2026-12-15."), "{body}");
        assert!(body.contains("kept as a backup first"));
        assert!(!body.contains("password") && !body.contains("payment order"), "{body}");
        assert!(body.ends_with("The next synchronization fetches the bookings since then."));

        let other = RestoreSummary { other_password: true, unfinished_orders: 3, ..summary() }.question();
        assert!(other.message.body.contains("opens with the password it had then"));
        assert!(other.message.body.contains("3 payment orders in it were not finished"));
        let empty = RestoreSummary { transactions: 0, newest_booking: None, accounts: 1, ..summary() }.question();
        assert!(empty.message.body.starts_with("1 account, no transactions."));
    }

    #[test]
    fn rows_say_why_how_big_and_which_password() {
        let entry = |kind, password| BackupEntry {
            id: listed_id(),
            kind,
            made: UNIX_EPOCH,
            size: 2_500_000,
            is_database: true,
            password,
        };
        let list = BackupList::of(
            &[
                entry(BackupKind::Made(BackupReason::Daily), PasswordEra::Current),
                entry(BackupKind::Made(BackupReason::BeforePasswordChange), PasswordEra::Earlier),
            ],
            DecimalSeparator::Period,
        );

        assert_eq!(list.rows[0].subtitle, "Automatic · 2.5 MB");
        assert_eq!(list.rows[1].subtitle, "Before a password change · 2.5 MB · Earlier password");
        assert_eq!(list.summary, "2 backups, 5.0 MB");
        assert_eq!(list.with_earlier_password, 1);
        assert_eq!(BackupList::of(&[], DecimalSeparator::Period).summary, "No backups");
    }

    fn listed_id() -> BackupId {
        BackupId::for_tests("2026-12-16T090507Z-daily.kfxdb")
    }

    #[test]
    fn every_kind_has_a_label_of_its_own() {
        let mut kinds: Vec<BackupKind> = [
            BackupReason::Daily,
            BackupReason::Manual,
            BackupReason::BeforeImport,
            BackupReason::BeforeAccountDeletion,
            BackupReason::BeforeCategoryDeletion,
            BackupReason::BeforePasswordChange,
            BackupReason::BeforeRestore,
            BackupReason::SetAside,
            BackupReason::Replaced,
        ]
        .into_iter()
        .map(BackupKind::Made)
        .collect();
        kinds.extend([
            BackupKind::Previous,
            BackupKind::Original { schema: 1 },
            BackupKind::Damaged,
            BackupKind::Unknown,
        ]);
        let mut labels: Vec<String> = kinds.into_iter().map(kind_label).collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), 13);
    }

    #[test]
    fn the_restored_toast_counts_missing_documents() {
        let restored = RestoredBackup { before_restore: None, unfinished_orders: 0, missing_documents: 0 };
        assert_eq!(restored.message().body, "Backup restored");
        assert_eq!(restored.orders_message(), None);
        let missing = RestoredBackup { missing_documents: 2, unfinished_orders: 1, ..restored };
        assert_eq!(missing.message().body, "Backup restored; 2 of its documents are missing");
        assert!(missing.orders_message().unwrap().body.starts_with("A payment order of the restored backup"));
    }
}
