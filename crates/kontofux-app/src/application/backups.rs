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
use std::future::Future;
use std::sync::Arc;
use std::time::SystemTime;

use futures_channel::oneshot;
use kontofux_core::{
    BackupCandidate, BackupError, BackupId, BackupReason, BackupSource, BackupUnlock, DatabaseError, PasswordEra,
};
use zeroize::Zeroizing;

use super::password::Opened;
use super::{App, Notice};
use crate::backups::{BackupList, BackupNowError, RestoreError, RestoreSummary, RestoredBackup};
use crate::host::KeepAlive;
use crate::lifecycle::{lock_decision, LockDecision, LockTrigger};
use crate::saver::Snapshot;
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
}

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
    /// (written on a worker), when automatic backups are on. For the risky
    /// changes: imports and deletions.
    pub fn with_backup<R>(&self, reason: BackupReason, change: impl FnOnce(&App) -> R) -> R {
        let before = self.settings().backups.automatic.then(|| self.save_snapshot()).flatten();
        let generation = self.saver().generation();
        let result = change(self);
        if let Some(before) = before {
            if self.saver().generation() != generation {
                self.spawn_backup(reason, before);
            }
        }
        result
    }

    /// Writes the version `snapshot` holds as a backup for `reason`.
    fn spawn_backup(&self, reason: BackupReason, snapshot: Snapshot) {
        let jobs = &self.0.backup_jobs;
        jobs.started();
        let keep_alive: KeepAlive = self.host().keep_alive();
        let writing = worker::run("kontofux-backup", move || {
            let Snapshot { file, key, database } = snapshot;
            file.back_up(reason, SystemTime::now(), BackupSource::Version { key: &key, database: &database })
        });
        let app = self.clone();
        self.host().spawn(Box::pin(async move {
            let made = writing.await;
            app.0.backup_jobs.ended();
            drop(keep_alive);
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
            let Some(snapshot) = app.save_snapshot() else {
                return Err(BackupNowError::Locked);
            };
            let made = worker::run("kontofux-backup", move || {
                let Snapshot { file, key, database } = snapshot;
                let now = SystemTime::now();
                match file.back_up(BackupReason::Manual, now, BackupSource::File) {
                    // The file is not what was written: the version itself.
                    Err(BackupError::Changed) => file.back_up(
                        BackupReason::Manual,
                        now,
                        BackupSource::Version { key: &key, database: &database },
                    ),
                    made => made,
                }
            })
            .await;
            match made {
                Ok(Ok(())) => Ok(()),
                Ok(Err(BackupError::NoSpace)) => Err(BackupNowError::NoSpace),
                Ok(Err(_)) | Err(_) => Err(BackupNowError::Failed),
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
        let path = self.dirs().database_path();
        async move {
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

    /// Deletes every backup that opens with another password than the
    /// session's (one the database had before); how many. Only while
    /// unlocked: the comparison needs the session's key.
    pub fn delete_backups_with_earlier_password(&self) -> impl Future<Output = Result<usize, ()>> + 'static {
        let path = self.dirs().database_path();
        let key = self.session().as_ref().map(|session| Arc::clone(&session.key));
        async move {
            let Some(key) = key else { return Err(()) };
            let deleted = worker::run("kontofux-backups", move || -> std::io::Result<usize> {
                let mut deleted = 0;
                for entry in kontofux_core::list_backups(&path, Some(&key))? {
                    if entry.password == PasswordEra::Earlier {
                        kontofux_core::delete_backup(&path, &entry.id)?;
                        deleted += 1;
                    }
                }
                Ok(deleted)
            })
            .await;
            match deleted {
                Ok(Ok(deleted)) => {
                    log::info!("Deleted {deleted} backups with an earlier password");
                    Ok(deleted)
                }
                Ok(Err(e)) => {
                    log::warn!("Could not delete the backups with an earlier password: {e}");
                    Err(())
                }
                Err(_) => Err(()),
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
        async move {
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
                let other_password = candidate.has_other_password(key.as_deref());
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
    /// closes) and starts it again from the restored database; observers
    /// hear [`super::AppObserver::session_started`] with what the restore
    /// did ([`super::Unlocked::restored`]). The database the restore
    /// replaced is kept as a backup first (restoring that undoes it).
    /// Refused while a bank operation holds the database; on failure the
    /// database file is unchanged (and locked).
    pub fn restore_backup(&self, checked: CheckedBackup) -> impl Future<Output = Result<(), RestoreError>> + 'static {
        let app = self.clone();
        async move {
            if app.session().is_some() {
                app.end_session_for_restore().await?;
            }
            // Every backup of the session is written (it held the file).
            app.0.backup_jobs.idle().await;
            let path = app.dirs().database_path();
            let candidate = checked.candidate;
            let restored = worker::run("kontofux-restore", move || {
                kontofux_core::restore_backup(&path, candidate, SystemTime::now())
            })
            .await;
            match restored {
                Ok(Ok((unlocked, restored))) => {
                    log::info!("Restored a backup");
                    app.start_session(unlocked, Opened::Restored(restored));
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
pub(super) fn restored_backup(restored: kontofux_core::Restored, unfinished_orders: usize) -> RestoredBackup {
    RestoredBackup {
        before_restore: restored.before_restore,
        unfinished_orders,
        missing_documents: restored.missing_documents,
    }
}
