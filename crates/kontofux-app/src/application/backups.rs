/* backups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The backups of the database: the policy the settings stand for, the
// backups before risky changes, "Back Up Now", the list, deleting, and
// restoring a backup, which ends the session and starts it again from the
// restored database (see docs/architecture.md, "Backups"). Every file
// operation runs on a worker; the texts are `crate::backups`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures_channel::oneshot;
use kontofux_core::{
    BackupCandidate, BackupClass, BackupError, BackupId, BackupReason, BackupSource, BackupUnlock, BlobId, CopyError,
    DatabaseError, FileVersion, ReplacedFile,
};
use zeroize::Zeroizing;

use super::password::Opened;
use super::{App, Notice};
use crate::backups::{BackupList, BackupNowError, RestoreError, RestoreSummary, RestoredBackup};
use crate::data_guard::UnfinishedVersion;
use crate::host::KeepAlive;
use crate::lifecycle::{lock_decision, LockDecision, LockTrigger};
use crate::save_copy::SaveCopyError;
use crate::saver::{KeepMyVersionError, Snapshot};
use crate::worker;

/// Backups being written on workers, so that a restore can wait for them
/// (each holds the database file, and with it its lock).
#[derive(Default)]
pub(super) struct BackupJobs {
    running: Cell<usize>,
    waiting: RefCell<Vec<oneshot::Sender<()>>>,
    /// Whether this session told already that a backup was skipped for
    /// lack of space (once per session).
    told_no_space: Cell<bool>,
    /// The backup before the last run of deleted statements began.
    before_statements: RefCell<Option<StatementBackup>>,
}

/// The backup made before a statement was deleted. It also does for the ones
/// deleted soon after it: a backup for each would push out the few others
/// kept from before a change (`kontofux_core::KEEP_BEFORE_CHANGE`), such as
/// the one from before an account was deleted.
struct StatementBackup {
    started: Instant,
    /// The documents of the version it holds.
    documents: HashSet<BlobId>,
}

/// How long the backup before a deleted statement does for further ones.
const STATEMENT_BACKUP_LASTS: Duration = Duration::from_secs(60 * 60);

impl BackupJobs {
    /// Waits until no backup is being written.
    fn idle(&self) -> impl Future<Output = ()> + 'static {
        let receiver = (self.running.get() > 0).then(|| {
            let (sender, receiver) = oneshot::channel();
            self.waiting.borrow_mut().push(sender);
            receiver
        });
        async move {
            if let Some(receiver) = receiver {
                let _ = receiver.await;
            }
        }
    }

    /// Whether the backup of a run of deleted statements holds `document`, so
    /// that deleting its statement at `now` needs none of its own.
    fn holds_statement(&self, document: BlobId, now: Instant) -> bool {
        self.before_statements.borrow().as_ref().is_some_and(|backup| {
            now.saturating_duration_since(backup.started) < STATEMENT_BACKUP_LASTS
                && backup.documents.contains(&document)
        })
    }

    fn started(&self) {
        self.running.set(self.running.get() + 1);
    }

    fn ended(&self) {
        self.running.set(self.running.get().saturating_sub(1));
        if self.running.get() == 0 {
            for waiter in self.waiting.take() {
                let _ = waiter.send(());
            }
        }
    }
}

/// A backup that decrypted, ready to be restored ([`App::restore_backup`]):
/// what it holds, to ask the user first.
pub struct CheckedBackup {
    candidate: BackupCandidate,
    summary: RestoreSummary,
}

impl std::fmt::Debug for CheckedBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckedBackup").field("summary", &self.summary).finish_non_exhaustive()
    }
}

impl CheckedBackup {
    /// What the backup holds and what restoring it changes.
    pub fn summary(&self) -> &RestoreSummary {
        &self.summary
    }
}

impl App {
    /// Makes the session's file follow the backup settings (at the start
    /// of a session and when they change).
    pub(super) fn apply_backup_policy(&self) {
        let policy = crate::backups::policy(self.settings().backups);
        if let Some(session) = self.session().as_ref() {
            session.file.set_backup_policy(policy);
        }
    }

    /// Runs `change` (one of the `mutate` commands); if it changed the
    /// database, the version from before is kept as a backup for `reason`
    /// (made on a worker), when automatic backups are on. For the risky
    /// changes: imports and deletions.
    pub fn with_backup<R>(&self, reason: BackupReason, change: impl FnOnce(&App) -> R) -> R {
        // The version's time, before the change: a save of the change that
        // drops a document may run before the backup is written, and must
        // date the document after the backup (see `DatabaseFile::back_up`).
        let taken = SystemTime::now();
        let before = self.settings().backups.automatic.then(|| self.save_snapshot()).flatten();
        // Nothing unsaved: the file on disk is that version, and a link of
        // it costs no space. Named before the change: a save of the change
        // may replace the file before the backup is made.
        let saved = before.as_ref().filter(|_| self.saver().all_saved()).map(|before| before.file.version());
        let generation = self.saver().generation();
        let result = change(self);
        if let Some(before) = before {
            if self.saver().generation() != generation {
                self.spawn_backup(reason, before, taken, saved);
            }
        }
        result
    }

    /// Runs `delete`, which deletes the statement with the document
    /// `document`, with a backup before it as [`Self::with_backup`]; without
    /// one if that of a statement deleted just before holds it as well. Its
    /// file is then dropped after that backup's time, so it is kept as long.
    pub(crate) fn with_statement_backup<R>(&self, document: BlobId, delete: impl FnOnce(&App) -> R) -> R {
        if self.0.backup_jobs.holds_statement(document, self.host().now()) {
            return delete(self);
        }
        self.with_backup(BackupReason::BeforeStatementDeletion, delete)
    }

    /// The next deleted statement gets a backup of its own: the last one may
    /// be gone, or be pushed out by others.
    pub(super) fn forget_statement_backup(&self) {
        self.0.backup_jobs.before_statements.take();
    }

    /// Keeps the version `snapshot` holds, taken at `taken`, as a backup
    /// for `reason`: a link of the file if that version was on disk as
    /// `saved` and the file still is it, else written.
    fn spawn_backup(&self, reason: BackupReason, snapshot: Snapshot, taken: SystemTime, saved: Option<FileVersion>) {
        let jobs = &self.0.backup_jobs;
        if reason.class() == BackupClass::BeforeChange {
            // Another reason ends the run of deleted statements.
            jobs.before_statements.replace((reason == BackupReason::BeforeStatementDeletion).then(|| {
                StatementBackup { started: self.host().now(), documents: snapshot.database.referenced_blobs() }
            }));
        }
        jobs.started();
        let keep_alive: KeepAlive = self.host().keep_alive();
        let writing = worker::run("kontofux-backup", move || {
            let Snapshot { file, key, database } = snapshot;
            let version = BackupSource::Version { key: &key, database: &database };
            match saved.map(|saved| file.back_up(reason, taken, BackupSource::File(saved))) {
                // Saved over meanwhile (or changed): the version itself.
                None | Some(Err(BackupError::Changed)) => file.back_up(reason, taken, version),
                Some(made) => made,
            }
        });
        let app = self.clone();
        self.host().spawn(Box::pin(async move {
            let made = writing.await;
            app.0.backup_jobs.ended();
            drop(keep_alive);
            if reason == BackupReason::BeforeStatementDeletion && !matches!(made, Ok(Ok(()))) {
                app.forget_statement_backup();
            }
            match made {
                Ok(Ok(())) => log::info!("Kept the database as a backup ({reason:?})"),
                Ok(Err(error)) => app.backup_not_made(error),
                Err(_) => log::warn!("Could not make a backup: the worker thread failed"),
            }
        }));
    }

    /// A backup was not made (best effort: logged); a full disk is told
    /// once per session.
    pub(crate) fn backup_not_made(&self, error: BackupError) {
        log::warn!("No backup made: {error:?}");
        if error == BackupError::NoSpace && !self.0.backup_jobs.told_no_space.replace(true) {
            self.notify_notice(Notice::BackupSkipped);
        }
    }

    /// A new session tells of a full disk again.
    pub(super) fn reset_backup_notices(&self) {
        self.0.backup_jobs.told_no_space.set(false);
    }

    /// Saves, then keeps the database file as a backup the user made
    /// ("Back Up Now"), never deleted automatically.
    pub fn back_up_now(&self) -> impl Future<Output = Result<(), BackupNowError>> + 'static {
        let app = self.clone();
        async move {
            if !app.flush().await {
                return Err(BackupNowError::NotSaved);
            }
            let taken = SystemTime::now();
            let Some(snapshot) = app.save_snapshot() else {
                return Err(BackupNowError::Locked);
            };
            let saved = snapshot.file.version();
            // Holds the file (and its lock): a restore waits for it.
            app.0.backup_jobs.started();
            let made = worker::run("kontofux-backup", move || {
                let Snapshot { file, key, database } = snapshot;
                match file.back_up(BackupReason::Manual, taken, BackupSource::File(saved)) {
                    // The file is not what was written: the version itself.
                    Err(BackupError::Changed) => file.back_up(
                        BackupReason::Manual,
                        taken,
                        BackupSource::Version { key: &key, database: &database },
                    ),
                    made => made,
                }
            })
            .await;
            app.0.backup_jobs.ended();
            match made {
                Ok(Ok(())) => Ok(()),
                Ok(Err(BackupError::NoSpace)) => Err(BackupNowError::NoSpace),
                Ok(Err(_)) | Err(_) => Err(BackupNowError::Failed),
            }
        }
    }

    /// Saves, then copies the database file to `destination`, a file the
    /// user chose ("Save a Copy…"; see [`kontofux_core::DatabaseFile::copy_to`]).
    pub fn save_copy(&self, destination: PathBuf) -> impl Future<Output = Result<(), SaveCopyError>> + 'static {
        let app = self.clone();
        async move {
            if !app.flush().await {
                return Err(SaveCopyError::NotSaved);
            }
            let Some(Snapshot { file, .. }) = app.save_snapshot() else {
                return Err(SaveCopyError::Locked);
            };
            // Holds the file (and its lock): a restore waits for it.
            app.0.backup_jobs.started();
            let keep_alive = app.host().keep_alive();
            let copied = worker::run("kontofux-copy", move || file.copy_to(&destination)).await;
            app.0.backup_jobs.ended();
            drop(keep_alive);
            match copied {
                Ok(Ok(())) => Ok(()),
                Ok(Err(CopyError::Changed)) => Err(SaveCopyError::Changed),
                Ok(Err(CopyError::IntoDataFolder)) => Err(SaveCopyError::IntoDataFolder),
                Ok(Err(CopyError::Io(e))) => {
                    log::warn!("Could not save a copy of the database: {e}");
                    Err(if is_disk_full(&e) { SaveCopyError::DiskFull } else { SaveCopyError::Failed })
                }
                Ok(Err(CopyError::EarlierFileLost(cause))) => {
                    log::warn!("Could not save a copy of the database: {cause}; the file that was there is lost");
                    let disk_full = matches!(&*cause, CopyError::Io(e) if is_disk_full(e));
                    Err(SaveCopyError::ChosenFileLost { disk_full })
                }
                Err(_) => {
                    log::warn!("Could not save a copy of the database: the worker thread failed");
                    Err(SaveCopyError::Failed)
                }
            }
        }
    }

    /// Saves the session's version over a database file that was replaced
    /// from outside ([`crate::saver::SaveFailure::ChangedOnDisk`]): that
    /// file is kept as a backup first (never deleted automatically), then
    /// the saves go on at once. If it can't be kept, nothing is saved over
    /// it. A file replaced once more meanwhile is refused again.
    pub fn keep_my_version(&self) -> impl Future<Output = Result<(), KeepMyVersionError>> + 'static {
        let app = self.clone();
        async move {
            let Some(Snapshot { file, database, .. }) = app.save_snapshot() else {
                return Err(KeepMyVersionError::Locked);
            };
            // Holds the file (and its lock): a restore waits for it.
            app.0.backup_jobs.started();
            let keep_alive = app.host().keep_alive();
            let now = SystemTime::now();
            let adopted = worker::run("kontofux-backup", move || file.adopt_outside_version(&database, now)).await;
            app.0.backup_jobs.ended();
            drop(keep_alive);
            match adopted {
                Ok(Ok(found)) => {
                    log::info!("Keeping this session's version: {found:?}");
                    app.retry_save();
                    Ok(())
                }
                Ok(Err(e)) => {
                    log::error!("Could not keep the database file replaced from outside: {e}");
                    Err(KeepMyVersionError::Failed)
                }
                Err(_) => {
                    log::error!("Could not keep the database file replaced from outside: the worker thread failed");
                    Err(KeepMyVersionError::Failed)
                }
            }
        }
    }

    /// The backups of the database, newest first; which password each
    /// opens with is compared with the session's (while locked: with the
    /// database file's).
    pub fn backups(&self) -> impl Future<Output = Result<BackupList, ()>> + 'static {
        let path = self.dirs().database_path();
        let key = self.session().as_ref().map(|session| Arc::clone(&session.key));
        let separator = self.settings().decimal_separator;
        async move {
            let listed =
                worker::run("kontofux-backups", move || kontofux_core::list_backups(&path, key.as_deref())).await;
            match listed {
                Ok(Ok(entries)) => Ok(BackupList::of(&entries, separator)),
                Ok(Err(e)) => {
                    log::warn!("Could not list the backups: {e}");
                    Err(())
                }
                Err(_) => {
                    log::warn!("Could not list the backups: the worker thread failed");
                    Err(())
                }
            }
        }
    }

    /// Deletes the backup `id`.
    pub fn delete_backup(&self, id: BackupId) -> impl Future<Output = Result<(), ()>> + 'static {
        self.forget_statement_backup();
        let path = self.dirs().database_path();
        let allowed = self.may_open_data();
        async move {
            allowed.map_err(|UnfinishedVersion| log::warn!("Not deleting a backup: {}", UnfinishedVersion::text()))?;
            let deleted = worker::run("kontofux-backups", move || kontofux_core::delete_backup(&path, &id)).await;
            match deleted {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => {
                    log::warn!("Could not delete a backup: {e}");
                    Err(())
                }
                Err(_) => {
                    log::warn!("Could not delete a backup: the worker thread failed");
                    Err(())
                }
            }
        }
    }

    /// Deletes the backups that open with another password than the
    /// session's, but those kept for what a restore replaced and files
    /// Kontofux didn't make (see [`crate::backups::deleted_with_other_password`]);
    /// how many. Only while unlocked: the comparison needs the session's
    /// key.
    pub fn delete_backups_with_other_password(&self) -> impl Future<Output = Result<usize, ()>> + 'static {
        self.forget_statement_backup();
        let path = self.dirs().database_path();
        let key = self.session().as_ref().map(|session| Arc::clone(&session.key));
        async move {
            let Some(key) = key else { return Err(()) };
            let deleted = worker::run("kontofux-backups", move || -> std::io::Result<usize> {
                let mut deleted = 0;
                for entry in kontofux_core::list_backups(&path, Some(&key))? {
                    if crate::backups::deleted_with_other_password(&entry) {
                        kontofux_core::delete_backup(&path, &entry.id)?;
                        deleted += 1;
                    }
                }
                Ok(deleted)
            })
            .await;
            match deleted {
                Ok(Ok(deleted)) => {
                    log::info!("Deleted {deleted} backups with another password");
                    Ok(deleted)
                }
                Ok(Err(e)) => {
                    log::warn!("Could not delete the backups with another password: {e}");
                    Err(())
                }
                Err(_) => Err(()),
            }
        }
    }

    /// How many backups open with another password than the session's
    /// (after a password change: an earlier one); `None` while locked or if
    /// they can't be read.
    pub(super) fn count_backups_with_other_password(&self) -> impl Future<Output = Option<usize>> + 'static {
        let path = self.dirs().database_path();
        let key = self.session().as_ref().map(|session| Arc::clone(&session.key));
        async move {
            let key = key?;
            let listed = worker::run("kontofux-backups", move || kontofux_core::list_backups(&path, Some(&key))).await;
            match listed {
                Ok(Ok(entries)) => {
                    Some(entries.iter().filter(|entry| entry.password == kontofux_core::PasswordEra::Other).count())
                }
                Ok(Err(e)) => {
                    log::warn!("Could not list the backups: {e}");
                    None
                }
                Err(_) => None,
            }
        }
    }

    /// Opens the backup `id` (made at `made`) to restore it: with the
    /// session's key if `password` is `None` (a backup with another
    /// password then says [`RestoreError::NeedsPassword`]), else with
    /// `password` (the key derivation runs). Changes nothing.
    pub fn check_backup(
        &self,
        id: BackupId,
        made: SystemTime,
        password: Option<Zeroizing<String>>,
    ) -> impl Future<Output = Result<CheckedBackup, RestoreError>> + 'static {
        let path = self.dirs().database_path();
        let key = self.session().as_ref().map(|session| Arc::clone(&session.key));
        let allowed = self.may_open_data();
        async move {
            allowed.map_err(|UnfinishedVersion| RestoreError::UnfinishedVersion)?;
            let with_password = password.is_some();
            if key.is_none() && !with_password {
                return Err(RestoreError::NeedsPassword);
            }
            let opened = worker::run("kontofux-backup-check", move || {
                let candidate = match (&password, &key) {
                    (Some(password), _) => kontofux_core::open_backup(&path, &id, BackupUnlock::Password(password)),
                    (None, Some(key)) => kontofux_core::open_backup(&path, &id, BackupUnlock::Key(key)),
                    (None, None) => Err(DatabaseError::WrongPassword),
                }?;
                let other_password = candidate.has_other_password(&path, key.as_deref());
                let summary = RestoreSummary::of(candidate.database(), made, other_password);
                Ok::<_, DatabaseError>(CheckedBackup { candidate, summary })
            })
            .await;
            match opened {
                Ok(Ok(checked)) => Ok(checked),
                Ok(Err(e)) => {
                    log::warn!("Could not open a backup: {e}");
                    Err(match e {
                        DatabaseError::WrongPassword if !with_password => RestoreError::NeedsPassword,
                        DatabaseError::WrongPassword | DatabaseError::EmptyPassword => RestoreError::WrongPassword,
                        DatabaseError::UnsupportedVersion(_) => RestoreError::NewerVersion,
                        DatabaseError::NotADatabase | DatabaseError::Corrupted(_) => RestoreError::Damaged,
                        _ => RestoreError::Failed,
                    })
                }
                Err(_) => Err(RestoreError::Failed),
            }
        }
    }

    /// Makes the checked backup the database. While unlocked: saves first,
    /// ends the session ([`LockTrigger::Restore`]: what shows the data
    /// closes) and starts it again from the restored database, if
    /// `still_wanted` says so once it is restored (else the restored
    /// database stays closed, as after an unlock nothing waits for);
    /// observers hear [`super::AppObserver::session_started`] with what the
    /// restore did ([`super::Unlocked::restored`]). The database the
    /// restore replaced is kept first: as a backup whose restore undoes it
    /// if this session saved it, else (locked: a damaged file) set aside
    /// for good. Refused while a bank operation holds the database; on
    /// failure the database file is unchanged (and locked).
    pub fn restore_backup(
        &self,
        checked: CheckedBackup,
        still_wanted: impl FnOnce() -> bool + 'static,
    ) -> impl Future<Output = Result<(), RestoreError>> + 'static {
        let app = self.clone();
        // A window closed meanwhile must not end the app before the
        // restored file is in place.
        let keep_alive: KeepAlive = self.host().keep_alive();
        async move {
            app.may_open_data().map_err(|UnfinishedVersion| RestoreError::UnfinishedVersion)?;
            let replaced = if app.session().is_some() {
                app.end_session_for_restore().await?;
                ReplacedFile::Saved
            } else {
                // The pages before unlocking offer a restore only for a
                // damaged (or missing) database.
                ReplacedFile::NotOpened
            };
            // Every backup of the session is written (it held the file).
            app.0.backup_jobs.idle().await;
            let path = app.dirs().database_path();
            let candidate = checked.candidate;
            let restored = worker::run("kontofux-restore", move || {
                kontofux_core::restore_backup(&path, candidate, replaced, SystemTime::now())
            })
            .await;
            drop(keep_alive);
            match restored {
                Ok(Ok((unlocked, restored))) => {
                    log::info!("Restored a backup");
                    app.start_session_if(unlocked, Opened::Restored(restored), still_wanted);
                    Ok(())
                }
                Ok(Err(DatabaseError::Locked)) => Err(RestoreError::AlreadyOpen),
                Ok(Err(e)) => {
                    log::error!("Could not restore a backup: {e}");
                    Err(RestoreError::Failed)
                }
                Err(_) => {
                    log::error!("Could not restore a backup: the worker thread failed");
                    Err(RestoreError::Failed)
                }
            }
        }
    }

    /// Saves and ends the session before a restore; refused while bank
    /// activity or a password change needs it, or the changes can't be
    /// saved.
    async fn end_session_for_restore(&self) -> Result<(), RestoreError> {
        if self.lock_state().bank_busy {
            return Err(RestoreError::BankBusy);
        }
        if !self.flush().await {
            return Err(RestoreError::NotSaved);
        }
        if self.session().is_none() {
            // Locked meanwhile: the restore goes on from the locked state.
            return Ok(());
        }
        match lock_decision(self.lock_state()) {
            LockDecision::Now => {
                self.lock_now(LockTrigger::Restore);
                Ok(())
            }
            LockDecision::AfterBankActivity => Err(RestoreError::BankBusy),
            LockDecision::AfterBriefOperation | LockDecision::AfterSave => Err(RestoreError::Busy),
            LockDecision::SaveFirst | LockDecision::NotWhileUnsaved => Err(RestoreError::NotSaved),
        }
    }
}

/// What the session start says about a restore.
pub(super) fn restored_backup(restored: kontofux_core::Restored) -> RestoredBackup {
    RestoredBackup {
        before_restore: restored.before_restore,
        unfinished_orders: restored.unfinished_orders,
        missing_documents: restored.missing_documents,
    }
}

/// Whether `error` says there is no room left for the copy.
pub(crate) fn is_disk_full(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}
