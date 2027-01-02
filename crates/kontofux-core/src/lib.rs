/* lib.rs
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

// Core business logic, domain models, and shared data structures for Kontofux.
// This crate has no UI dependencies and can be used by any frontend.
//
// See docs/architecture.md for the data model, the database format and its
// versioning policy, and the encryption design.

// The one exception is fs_atomic.rs's renameat2 call (docs/architecture.md,
// "Portability").
#![deny(unsafe_code)]

mod attachments;
mod backups;
mod balance_history;
mod bank_link;
pub mod consistency;
pub mod contacts;
mod crypto;
mod database;
mod demo_data;
pub mod depot;
mod error;
mod fingerprint;
mod fs_atomic;
mod held_orders;
mod import;
mod known_balance;
mod leftovers;
mod login_pin;
mod model;
mod number_format;
mod payments;
mod plugins;
pub mod recipients;
pub mod reports;
#[cfg(test)]
mod robustness;
mod schema;
mod settings;
mod statement_schedule;
mod storage;
mod sync;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod test_util;
mod transactions;

/// Records the largest allocation, for the mutation tests' allocation
/// limits (`robustness`).
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: kontofux_fuzz::TrackingAllocator = kontofux_fuzz::TrackingAllocator;

use std::path::Path;

// The value types and input rules live in `kontofux-model`, which the bank
// helper uses without this crate's storage and cryptography; re-exported so
// the app sees one crate.
pub use kontofux_model::{
    exact_bytes, extras, fints, import_profile, listed_times, offline_demo, plugin, sepa, text, BankAccount,
    BankExtras, BankService, BookingStatus, Currency, CurrencyError, DebitDetails, Decimal, DecimalError,
    ExemptionChange, ExemptionDetails, ExemptionPlace, ExemptionProblem, HeldExemptionOrder, InvalidDate,
    InvalidIdentifier, Isin, ListedExemptionOrder, MaritalStatus, Money, MoneyError, NotReturnable, ParseMoneyError,
    PendingListFailure, PendingReport, PriceUnit, Quantity, QuantityKind, ReturnReason, ReturnableDebit, SecurityPrice,
    TrustedPayee, TrustedPayeeDetails, TrustedPayeeOrder, TrustedPayeeParts, TrustedPayeeProblem, Wkn,
    MAX_ENTRY_NAME_LEN, MAX_SUSPENDED_EXECUTIONS,
};

pub use attachments::{
    content_hash, AttachmentError, BlobError, BlobStore, GarbageReport, NewStatement, StatementCounts, StoredBlob,
    MAX_ATTACHMENT_LEN, UNREFERENCED_BLOB_GRACE,
};
pub use backups::{BackupClass, BackupEntry, BackupId, BackupKind, BackupReason, PasswordEra, KEEP_BEFORE_CHANGE};
pub use balance_history::{Assumed, BalanceHistory, LeftOut, OverviewFigures};
pub use bank_link::{LinkDecision, LinkError, LinkProposal, LinkedAt, SwitchRefusal, SwitchStart, SOURCE_OVERLAP_DAYS};
pub use crypto::{BlobKey, DatabaseKey};
pub use database::{
    AccountDeletion, ArrangeError, CardPaymentError, Database, GroupNameError, IdCounters, ReferenceAccountError,
    SameAsError,
};
pub use error::{Corruption, DatabaseError, FormatVersion, IoAction};
pub use fingerprint::{FingerprintKey, FingerprintScheme, TransactionFingerprint};
pub use fs_atomic::write_new_private_file;
pub use held_orders::{
    HeldAttempt, HeldFetching, HeldItems, HeldKind, HeldList, HeldOutcome, HeldStored, ReadHeldOrders, MAX_HELD_ORDERS,
};
pub use import::{
    displayable_file_name, DuplicateConfidence, DuplicateDecision, DuplicateDecisions, ImportAccountMatch, ImportBatch,
    ImportCounts, ImportOutcome, ImportPart, ImportRecord, ImportRemoval, ImportSummary, ParsedStatement,
    PossibleDuplicate, ProfileUsed, SavedImportProfile, MAX_IMPORT_BATCHES, MAX_IMPORT_FILE_LEN,
    MAX_IMPORT_FILE_NAME_LEN, POSSIBLE_DUPLICATE_DAYS,
};
pub use known_balance::{BalanceTrace, KnownSince, UnknownBalance, FIRST_SYNC_DAYS};
pub use leftovers::Leftovers;
pub use login_pin::{LoginSecret, LoginSecretError, PinChange, PinStorage};
pub use model::{
    Account, AccountGroup, AccountLink, AccountServices, AccountType, Attachment, AttachmentKind, Availability,
    BackendId, BackendIdError, BackendState, BankConnection, BlobId, CardPayment, CollectivePayment, ConnectionKind,
    Date, DismissedBooking, DoubtReason, FinTsPinTan, FinTsTanMethod, HeldPayment, HeldStandingOrder, HeldTransfer,
    ImportFormat, ImportedIn, InstantStatus, LeadDays, ListedStandingOrder, ListedSuspension, ListedTransfer,
    MoreServices, NotSentReason, OtherOrder, OtherOrderKind, PayeeVerification, PaymentOrder, PaymentOrderEvent,
    PaymentOrderKind, PaymentOrderState, Repayment, ReturnedDebit, StandingOrderChangeRules, StandingOrderPart,
    StandingOrderPeriod, StandingOrderSchedule, StandingOrderSuspension, StatementInfo, StatementRecord, Timestamp,
    TrackedOrder, TrackedStatus, Transaction, TransactionProvenance, TransactionSource,
};
pub use number_format::{NumberFormat, ParseDecimalError};
pub use payments::{
    generate_end_to_end_reference, ExemptionList, InstantReport, LoginOrder, LoginOrderRefusal, PaymentDraft,
    PaymentOrderError, PaymentOutcome, PaymentProblem, PaymentRules, Reconciliation, TrustedPayeeList,
};
pub use plugins::{
    ApprovalError, LoginPermission, PluginApproval, PluginLinks, PluginPermissions, PluginRegistry, TrustedKey,
};
pub use reports::Category;
pub use settings::{
    AutoLock, BackupInterval, BackupSettings, ColorPalette, DateStyle, DecimalSeparator, FlickerSettings, Language,
    Settings, SettingsError,
};
pub use statement_schedule::{Pause, StatementAttempt, StatementFetch, StatementOutcome, StatementSchedule, Weekday};
pub use storage::{
    BackupCandidate, BackupError, BackupPolicy, BackupSource, BackupUnlock, Conversion, CopyError, DatabaseFile,
    FileVersion, OutsideVersion, ReplacedFile, Restored, SaveReport, UnlockedDatabase,
};
pub use sync::{
    also_reported, AlsoReportedAs, BalanceUpdate, BankStatement, LeftOutEntry, MatchedElsewhere, PossibleDuplicateOf,
    SwitchLeftOut, SyncBalance, SyncBatch, SyncError, SyncSummary, SyncedTransactions, MAX_DISMISSED_PER_ACCOUNT,
    MAX_STATEMENTS_PER_ACCOUNT,
};
pub use transactions::Transactions;

/// A granularity for [`Database::balance_history`]'s chart data.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum BalancePeriod {
    Day,
    Week,
    #[default]
    Month,
    Quarter,
    Year,
}

/// Most points [`Database::balance_history`] returns per currency: the
/// newest periods (with the `Day` period about 13 years).
pub const MAX_BALANCE_POINTS: usize = 5_000;

/// One balance-history data point — see [`Database::balance_history`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalancePoint {
    /// The first date covered by this point's period (e.g. the Monday of a
    /// week, or January 1st for a year).
    ///
    /// Deliberately not a pre-formatted label: turning this into an axis
    /// label needs to know the requested [`BalancePeriod`] as well as a
    /// localized month name, both UI concerns this crate leaves to
    /// `kontofux-gnome`'s `chart` module.
    pub period_start: Date,
    /// The balance at the end of the period, in the series' currency.
    pub balance: Money,
    /// How many of the accounts it is of are left out, as their balance
    /// isn't known then.
    pub missing: u32,
}

/// Opens the database file at `path` with `password`.
///
/// Runs the password key derivation (Argon2id, deliberately slow — call it
/// off the UI thread). Files written by a newer Kontofux are refused with
/// [`DatabaseError::UnsupportedVersion`] before any key derivation, and a
/// database another Kontofux process has open with
/// [`DatabaseError::Locked`]; the returned [`DatabaseFile`] holds that lock
/// until it is dropped. A file whose key derivation is cheaper than this
/// build recommends is rewritten with stronger parameters (one more key
/// derivation).
pub fn open_database(path: &Path, password: &str) -> Result<UnlockedDatabase, DatabaseError> {
    storage::open(path, password)
}

/// Creates a new database file at `path`, encrypted with `password`.
///
/// `demo_data_until` controls whether it's pre-populated with fake starter
/// accounts and about 14 months of transactions ending on that day (only
/// ever appropriate for a `--dev` run — a real user's brand new database
/// should start with real content, not demo data) or left empty aside from
/// the default category tree.
///
/// Never overwrites an existing file ([`DatabaseError::AlreadyExists`]),
/// and refuses next to backups of an earlier database
/// ([`DatabaseError::LeftoversExist`], see [`database_leftovers`]).
/// Runs the key derivation, so call it off the UI thread.
pub fn create_database(
    path: &Path,
    password: &str,
    demo_data_until: Option<Date>,
) -> Result<UnlockedDatabase, DatabaseError> {
    storage::create(path, password, demo_data_until)
}

/// Changes the password of the database `key` was unlocked from, if
/// `current_password` is right ([`DatabaseError::WrongPassword`]
/// otherwise): returns a key with a new random data key, wrapped with
/// `new_password` (KDF parameters at least the recommended ones). Someone
/// who knows the old password and has an old copy of the file can open
/// nothing written with the new key.
///
/// Nothing is written: the change takes effect when the database is next
/// saved with the returned key, which replaces the file atomically (until
/// then it still opens with the current password; afterwards only with the
/// new one) and first keeps the file from before in `backups/`. Backups
/// are never rewritten: each still opens with the password it was made
/// with. Attachment blobs stay readable: each has its own key, stored in
/// the database. Runs the key derivation twice, so call it off the UI
/// thread.
pub fn change_password(
    key: &DatabaseKey,
    current_password: &str,
    new_password: &str,
) -> Result<DatabaseKey, DatabaseError> {
    storage::change_password(key, current_password, new_password)
}

/// Encrypts `database` with the already unlocked `key` and atomically
/// rewrites `file`, keeping the previous generation as backup (and the
/// automatic backup when it is due, see [`DatabaseFile::set_backup_policy`]).
/// No key derivation: fast enough to run after every change, though it
/// still does file I/O and belongs off the UI thread.
///
/// Refuses with [`DatabaseError::ChangedOnDisk`] to overwrite a file that
/// something else replaced since this session read or last wrote it.
pub fn save_database(file: &DatabaseFile, key: &DatabaseKey, database: &Database) -> Result<SaveReport, DatabaseError> {
    file.save(key, database)
}

/// The schema version the header of the database file at `path` names,
/// read without the password and unauthenticated: for labels and logs only
/// (e.g. which version a file Kontofux can't read was written with).
/// `None` if the file is no database file; [`std::io::ErrorKind::NotFound`]
/// is `Ok(None)` too. Reads the first 150 bytes only.
pub fn peek_schema_version(path: &Path) -> std::io::Result<Option<u32>> {
    storage::peek_schema_version(path)
}

/// The schema version this build writes; a database file with an older
/// one is converted when it is opened (see [`peek_schema_version`]).
pub const CURRENT_SCHEMA_VERSION: u32 = schema::CURRENT_VERSION;

/// Whether that schema version is released. If not, only demo data may be
/// opened: the format may still change.
pub const CURRENT_SCHEMA_RELEASED: bool = schema::CURRENT_VERSION_RELEASED;

/// The time of the oldest content any backup of the database at `path`
/// holds (`.bak`, `.v<N>.bak`, legacy `.damaged` files, `backups/`), for
/// [`BlobStore::collect_garbage`]: attachment files retired after it may
/// still belong to a backup. `None` without backups. Does file I/O: call
/// it off the UI thread.
pub fn oldest_backup_time(path: &Path) -> std::io::Result<Option<std::time::SystemTime>> {
    backups::oldest_content_time(path)
}

/// The backups of the database at `path`, newest first (see
/// [`BackupEntry`]): those in `backups/` and the older copies next to the
/// file (`.bak`, `.v<N>.bak`, `.damaged`). Which password each opens with
/// is told by comparing its key block with `key`'s (the session's), or,
/// while the database is locked, with the database file's. Reads only the
/// first bytes of each file: call it off the UI thread.
pub fn list_backups(path: &Path, key: Option<&DatabaseKey>) -> std::io::Result<Vec<BackupEntry>> {
    backups::list(path, key.map(|key| key.key_block().as_slice()))
}

/// Deletes the backup `id` of the database at `path`, durably (one that is
/// gone already counts as deleted). Does file I/O: call it off the UI
/// thread.
pub fn delete_backup(path: &Path, id: &BackupId) -> std::io::Result<()> {
    backups::delete(path, id)
}

/// Opens the backup `id` of the database at `path` to restore it (see
/// [`restore_backup`]), changing nothing: decrypts it with the session's
/// key or with the password it was made with ([`BackupUnlock`]), and
/// decodes it. [`DatabaseError::Corrupted`] means it is damaged and can't
/// be restored; [`DatabaseError::WrongPassword`] with a key means it was
/// made with another password. Runs the key derivation for a password:
/// call it off the UI thread.
pub fn open_backup(path: &Path, id: &BackupId, unlock: BackupUnlock<'_>) -> Result<BackupCandidate, DatabaseError> {
    storage::open_backup(path, id, unlock)
}

/// Makes the opened backup `candidate` the database at `path` and returns
/// it open, without a second key derivation: the current file is kept
/// first (as `replaced` says: a `before-restore` backup, whose restore
/// undoes it, or a `set-aside` file), the backup's unfinished payment
/// orders get an unknown outcome, and the backup replaces the file
/// atomically. Refuses with [`DatabaseError::Locked`] while a session has
/// the database open; on failure the database file is unchanged. Does file
/// I/O: call it off the UI thread.
pub fn restore_backup(
    path: &Path,
    candidate: BackupCandidate,
    replaced: ReplacedFile,
    now: std::time::SystemTime,
) -> Result<(UnlockedDatabase, Restored), DatabaseError> {
    storage::restore(path, candidate, replaced, now)
}

/// What an earlier database left next to the database file at `path`:
/// its backups and documents (counts only, nothing is opened). Next to a
/// missing database file they mean the database was lost or moved, and
/// creating a new one would endanger them: [`create_database`] refuses
/// while they hold backups ([`DatabaseError::LeftoversExist`]). Does file
/// I/O: call it off the UI thread.
pub fn database_leftovers(path: &Path) -> std::io::Result<Leftovers> {
    leftovers::find(path)
}

/// The name of the folder [`set_aside_database_leftovers`] moves the
/// leftovers into at `now` (`orphaned-<UTC time>`, next to the database).
pub fn leftovers_folder_name(now: std::time::SystemTime) -> String {
    leftovers::folder_name(now)
}

/// Moves the leftovers of an earlier database next to the missing file at
/// `path` into the folder [`leftovers_folder_name`] names, by renaming:
/// nothing is copied or deleted. Returns that folder, `None` if nothing
/// was left. Refuses with [`DatabaseError::AlreadyExists`] if the database
/// file exists and with [`DatabaseError::Locked`] while it is open; after a
/// failure, calling it again with the same `now` moves the rest into the
/// same folder. Does file I/O: call it off the UI thread.
pub fn set_aside_database_leftovers(
    path: &Path,
    now: std::time::SystemTime,
) -> Result<Option<std::path::PathBuf>, DatabaseError> {
    storage::set_aside_leftovers(path, now)
}

/// Loads user preferences from `path`, creating the file with default
/// settings first if it doesn't exist yet (see [`Settings::default`]).
/// Elements that are missing or hold an unknown value read as their
/// default; [`SettingsError::Parse`] means the file as a whole is not
/// readable. Leftover temp files of interrupted writes are removed.
///
/// Unlike the database, settings are plain text and unencrypted, so this
/// needs no password and is cheap enough to call directly on the main
/// thread.
pub fn load_or_create_settings(path: &Path) -> Result<Settings, SettingsError> {
    settings::load_or_create(path)
}

/// Moves an unreadable settings file aside to `<path>.broken` (replacing an
/// older one there), so that writing new settings doesn't destroy what
/// the user may want to recover. Returns the new path.
pub fn set_aside_broken_settings(path: &Path) -> Result<std::path::PathBuf, SettingsError> {
    settings::set_aside(path)
}

/// (Re)writes `settings` as plain XML to `path`.
pub fn save_settings(path: &Path, settings: &Settings) -> Result<(), SettingsError> {
    settings::save(path, settings)
}
