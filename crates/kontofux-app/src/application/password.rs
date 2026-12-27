/* password.rs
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

// Choosing the first page, unlocking and creating the database (or
// starting over next to what an earlier one left), and changing its
// password. Each runs the deliberately slow password key derivation (or
// its file I/O) on a worker thread. Passwords arrive in zeroize-on-drop
// memory and are moved into the worker, never copied; only the unlocked
// data key is kept.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use kontofux_core::{BlobId, DatabaseError, DatabaseKey, UnlockedDatabase};
use zeroize::Zeroizing;

use super::App;
use crate::backups::RestoredBackup;
use crate::change::Change;
use crate::data_guard::UnfinishedVersion;
use crate::password_dialog::{ChangePasswordError, PasswordChanged};
use crate::session::Session;
use crate::unlock_page::{Converted, CreateError, FirstPage, StartOver, StartOverError, UnlockError, UnlockStage};
use crate::worker;

/// How the session's database came to be open.
#[derive(Debug)]
pub(super) enum Opened {
    Unlocked,
    /// Just created: nothing in `attachments/` can be its own.
    Created,
    /// A backup was restored (see `App::restore_backup`).
    Restored(kontofux_core::Restored),
}

/// A database was unlocked or created, and its session started; what the
/// session found left from the last run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlocked {
    /// Payments the app stopped sending last time: their outcome is
    /// unknown, they are never resent; the user has to be told.
    pub interrupted_payments: usize,
    /// The session started from a restored backup: tell the user (and
    /// offer to undo it).
    pub restored: Option<RestoredBackup>,
    /// The database was converted from an older format: tell the user
    /// once, and where the old file is.
    pub converted: Option<Converted>,
}

impl App {
    /// The page to show first while the database is locked (see
    /// [`FirstPage::of`]); looks at the data directory on a worker.
    pub fn first_page(&self) -> impl Future<Output = FirstPage> + 'static {
        let path = self.dirs().database_path();
        async move {
            let found = worker::run("kontofux-first-page", move || {
                (path.try_exists(), kontofux_core::database_leftovers(&path))
            })
            .await;
            match found {
                Ok((exists, left)) => FirstPage::of(exists, left),
                Err(_) => {
                    log::warn!("Could not check for the database file: the worker thread failed");
                    FirstPage::Login
                }
            }
        }
    }

    /// What starting over would do now, to ask the user
    /// ([`StartOver::question`]) before [`Self::start_over`]: after a start
    /// over that failed part way, the same folder again.
    pub fn plan_start_over(&self) -> StartOver {
        StartOver { at: self.0.failed_start_over.get().unwrap_or_else(std::time::SystemTime::now) }
    }

    /// Moves what an earlier database left next to the missing file into
    /// the folder `plan` names (nothing is deleted), so that a new database
    /// can be created ([`FirstPage::Setup`]).
    pub fn start_over(&self, plan: StartOver) -> impl Future<Output = Result<(), StartOverError>> + 'static {
        let app = self.clone();
        async move {
            app.may_open_data().map_err(|UnfinishedVersion| StartOverError::UnfinishedVersion)?;
            let path = app.dirs().database_path();
            let moved =
                worker::run("kontofux-start-over", move || kontofux_core::set_aside_database_leftovers(&path, plan.at))
                    .await;
            let result = match moved {
                Ok(Ok(folder)) => {
                    if let Some(folder) = folder {
                        log::info!("Moved the leftovers of an earlier database to {}", folder.display());
                    }
                    Ok(())
                }
                Ok(Err(DatabaseError::Locked)) => Err(StartOverError::AlreadyOpen),
                Ok(Err(DatabaseError::AlreadyExists(_))) => Err(StartOverError::DatabaseFound),
                Ok(Err(e)) => {
                    log::error!("Could not move the leftovers of an earlier database aside: {e}");
                    Err(StartOverError::Failed)
                }
                Err(_) => {
                    log::error!("Could not move the leftovers of an earlier database aside: the worker thread failed");
                    Err(StartOverError::Failed)
                }
            };
            app.0.failed_start_over.set(result.is_err().then_some(plan.at));
            result
        }
    }

    /// Unlocks the database with `password` and starts its session
    /// (observers hear [`super::AppObserver::session_started`]), if
    /// `still_wanted` says so once the key is derived: what asked may have
    /// gone meanwhile (the user closed the window). If not, the database
    /// is closed again untouched and the result is `Ok(None)`: nothing
    /// unlocks, and the next unlock finds what the last run left.
    /// `on_stage` hears once, before the key derivation, whether the
    /// database is also converted from an older format (from its header,
    /// unauthenticated: only for the label).
    pub fn unlock(
        &self,
        password: Zeroizing<String>,
        still_wanted: impl FnOnce() -> bool + 'static,
        on_stage: impl FnOnce(UnlockStage) + 'static,
    ) -> impl Future<Output = Result<Option<Unlocked>, UnlockError>> + 'static {
        let app = self.clone();
        async move {
            app.may_open_data().map_err(|UnfinishedVersion| UnlockError::UnfinishedVersion)?;
            let path = app.dirs().database_path();
            let header_path = path.clone();
            let schema = worker::run("kontofux-unlock", move || kontofux_core::peek_schema_version(&header_path)).await;
            let older = matches!(schema, Ok(Ok(Some(version))) if version < kontofux_core::CURRENT_SCHEMA_VERSION);
            on_stage(if older { UnlockStage::Converting } else { UnlockStage::Unlocking });
            let opened = worker::run("kontofux-unlock", move || {
                let opened = kontofux_core::open_database(&path, &password);
                // Which version wrote what can't be read, for the report.
                let schema = match &opened {
                    Err(e) if UnlockError::of(e, &path) == UnlockError::Unsupported => {
                        kontofux_core::peek_schema_version(&path).ok().flatten()
                    }
                    _ => None,
                };
                (opened, schema)
            })
            .await;
            match opened {
                Ok((Ok(unlocked), _)) => {
                    let started = app.start_session_if(unlocked, Opened::Unlocked, still_wanted);
                    let allowed = app.with_database(|database| database.plugins().allowed()).unwrap_or(false);
                    if started.is_some() && allowed {
                        // Updates of approved plugins that need no one's
                        // say; the bundles are read on a worker. Nothing
                        // is read while plugins aren't allowed.
                        let refreshing = app.clone();
                        app.host().spawn(Box::pin(async move {
                            crate::plugins::refresh(&refreshing).await;
                        }));
                    }
                    Ok(started)
                }
                Ok((Err(e), schema)) => {
                    match schema {
                        Some(schema) => log::warn!("Failed to unlock database (schema version {schema}): {e}"),
                        None => log::warn!("Failed to unlock database: {e}"),
                    }
                    Err(UnlockError::of(&e, &app.dirs().database_path()))
                }
                Err(_) => {
                    log::error!("Failed to unlock database: the worker thread failed");
                    Err(UnlockError::Failed)
                }
            }
        }
    }

    /// Creates the database, encrypted with `password` (in dev mode with
    /// demo data up to today), and starts its session if `still_wanted`
    /// says so, as for [`Self::unlock`] (if not, the file stays, locked).
    /// The caller checked the password
    /// (`unlock_page::validate_new_password`, and asked about a weak one).
    pub fn create(
        &self,
        password: Zeroizing<String>,
        still_wanted: impl FnOnce() -> bool + 'static,
    ) -> impl Future<Output = Result<Option<Unlocked>, CreateError>> + 'static {
        let app = self.clone();
        async move {
            app.may_open_data().map_err(|UnfinishedVersion| CreateError::UnfinishedVersion)?;
            let path = app.dirs().database_path();
            // Demo data (dev mode only) ends today.
            let demo_data_until = crate::dev_mode::is_dev_mode().then(crate::dates::today);
            let created = worker::run("kontofux-create", move || {
                kontofux_core::create_database(&path, &password, demo_data_until)
            })
            .await;
            match created {
                Ok(Ok(unlocked)) => {
                    let started = app.start_session_if(unlocked, Opened::Created, still_wanted);
                    if started.is_some() {
                        // Dev mode only: the demo plugins (nothing otherwise).
                        crate::plugins::dev_seed::seed_new_dev_database(&app).await;
                    }
                    Ok(started)
                }
                Ok(Err(DatabaseError::Locked)) => Err(CreateError::AlreadyOpen),
                Ok(Err(DatabaseError::LeftoversExist)) => {
                    log::warn!("Did not create a database: backups or documents of an earlier one are next to it");
                    Err(CreateError::LeftoversFound)
                }
                Ok(Err(e)) => {
                    log::error!("Failed to create database: {e}");
                    Err(CreateError::Failed)
                }
                Err(_) => {
                    log::error!("Failed to create database: the worker thread failed");
                    Err(CreateError::Failed)
                }
            }
        }
    }

    /// Changes the password from `current` to `new` and saves the database
    /// with the new key; says whether that reached the disk. The caller
    /// checked the new password as for [`Self::create`]. A lock waits for
    /// the key derivation.
    pub fn change_password(
        &self,
        current: Zeroizing<String>,
        new: Zeroizing<String>,
    ) -> impl Future<Output = Result<PasswordChanged, ChangePasswordError>> + 'static {
        let app = self.clone();
        async move {
            let key = app.session().as_ref().map(|session| Arc::clone(&session.key));
            let Some(key) = key else {
                return Err(ChangePasswordError::Locked);
            };
            // A lock meanwhile would drop the new key with the session; it
            // waits the second or so this takes.
            let _unlocked = app.hold_unlocked_briefly();
            let derived =
                worker::run("kontofux-password", move || kontofux_core::change_password(&key, &current, &new)).await;
            let new_key = match derived {
                Ok(Ok(new_key)) => new_key,
                Ok(Err(DatabaseError::WrongPassword)) => return Err(ChangePasswordError::WrongPassword),
                Ok(Err(e)) => {
                    log::error!("Could not change the password: {e}");
                    return Err(ChangePasswordError::Failed);
                }
                Err(_) => {
                    log::error!("Could not change the password: the key derivation worker failed");
                    return Err(ChangePasswordError::Failed);
                }
            };
            if !app.replace_session_key(Arc::new(new_key)) {
                return Err(ChangePasswordError::Locked);
            }
            // Saving keeps a backup from before the change, and the earlier
            // ones open with the earlier password.
            app.forget_statement_backup();
            if !app.flush().await {
                return Ok(PasswordChanged::NotSavedYet);
            }
            // Every backup is older than the change: one with another
            // password has an earlier one.
            let with_earlier_password = app.count_backups_with_other_password().await.unwrap_or(0);
            Ok(PasswordChanged::Saved { with_earlier_password })
        }
    }

    /// Starts the session of the just-opened database, unless
    /// `still_wanted` says no: then dropping it closes the file (and
    /// wipes the key), as if it had never been opened.
    pub(super) fn start_session_if(
        &self,
        unlocked: UnlockedDatabase,
        opened: Opened,
        still_wanted: impl FnOnce() -> bool,
    ) -> Option<Unlocked> {
        if !still_wanted() {
            log::info!("Closed the opened database again: nothing asks for it any more");
            return None;
        }
        Some(self.start_session(unlocked, opened))
    }

    /// Makes the just-opened database the session: the saver, the
    /// analysis and the inactivity check begin; what the last run left
    /// behind is cleaned up; observers show the session and what was
    /// found; old attachment files are collected, unless the database was
    /// just created: documents in the directory then belong to an earlier
    /// database, and referring to none of them must not delete them.
    pub(super) fn start_session(&self, unlocked: UnlockedDatabase, opened: Opened) -> Unlocked {
        let referenced = unlocked.database.referenced_blobs();
        let converted = unlocked.conversion.as_ref().map(|conversion| Converted {
            from_schema: conversion.from_schema,
            original: conversion
                .original
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        });
        self.0.session.replace(Some(Session {
            database: Arc::new(unlocked.database),
            key: Arc::new(unlocked.key),
            file: Arc::new(unlocked.file),
        }));
        self.apply_backup_policy();
        self.reset_backup_notices();
        self.0.saver.begin_session(self);
        self.0.analysis.begin_session(self);
        self.0.idle.start(self);
        let created = matches!(opened, Opened::Created);
        let restored = match opened {
            Opened::Restored(restored) => Some(restored),
            Opened::Unlocked | Opened::Created => None,
        };
        let mut started = self.clean_up_last_run(restored);
        if let Some(converted) = &converted {
            log::info!("Converted the database from schema version {}", converted.from_schema);
            // Saved in the new format at once: the old one stays as it is
            // (and is written beside it, where it could not be linked).
            self.record_change(&Change::Hidden.into());
            self.hurry_save();
        }
        started.converted = converted;
        let told = started.clone();
        self.0.observers.tell(|observer| observer.session_started(told.clone()));
        if !created {
            self.collect_attachment_garbage(referenced);
        }
        started
    }

    /// Cleans up what the last run left behind, before observers show the
    /// session: payments it stopped sending (their outcome is unknown,
    /// they are never resent) and logins a bank setup left when the app
    /// stopped before it finished (nothing refers to them any more). Saved
    /// like any change; observers hear of it only through
    /// `session_started`, which shows everything anew.
    /// After a restore (`restored`), the payment orders that were not
    /// finished in the backup have an unknown outcome already (the restore
    /// wrote them so): they are reported with it.
    fn clean_up_last_run(&self, restored: Option<kontofux_core::Restored>) -> Unlocked {
        let cleaned = self.apply(|db| {
            let now = kontofux_core::Timestamp::now();
            let interrupted = db.recover_interrupted_payments(now).len();
            (interrupted, kontofux_banking_app::login_states::remove_unused(db))
        });
        let (interrupted, unused_logins) = cleaned.unwrap_or_default();
        if unused_logins > 0 {
            log::info!("Removed {unused_logins} bank login(s) no connection uses");
        }
        if interrupted > 0 || unused_logins > 0 {
            self.record_change(&Change::Hidden.into());
        }
        Unlocked {
            interrupted_payments: interrupted,
            restored: restored.map(super::backups::restored_backup),
            converted: None,
        }
    }

    /// Replaces the session's key (after a password change) and saves
    /// with it. `false` if no database is unlocked.
    fn replace_session_key(&self, key: Arc<DatabaseKey>) -> bool {
        let replaced = match self.0.session.borrow_mut().as_mut() {
            Some(session) => {
                session.key = key;
                true
            }
            None => false,
        };
        if replaced {
            self.0.saver.changed(self);
        }
        replaced
    }

    /// Removes attachment blobs the just unlocked database doesn't refer
    /// to (left by a crash before a save, or by removed statements), on a
    /// worker thread. Only old ones, and only those no backup may still
    /// refer to: a statement stored while this runs is not in `referenced`,
    /// and a restored backup must find its documents; see
    /// `kontofux_core::BlobStore::collect_garbage`. If the backups can't be
    /// checked, nothing is removed.
    fn collect_attachment_garbage(&self, referenced: HashSet<BlobId>) {
        let store = self.dirs().attachment_store();
        let path = self.dirs().database_path();
        let collecting = worker::run("kontofux-attachments", move || {
            let oldest_backup = kontofux_core::oldest_backup_time(&path)
                .map_err(|e| format!("the backups could not be checked: {e}"))?;
            store.collect_garbage(&referenced, std::time::SystemTime::now(), oldest_backup).map_err(|e| e.to_string())
        });
        self.host().spawn(Box::pin(async move {
            match collecting.await {
                Ok(Ok(report)) => {
                    if report.removed > 0 {
                        log::info!("Removed {} unused attachment files", report.removed);
                    }
                    if !report.missing.is_empty() {
                        log::warn!("{} attachment files are missing", report.missing.len());
                    }
                }
                Ok(Err(e)) => log::warn!("Could not clean up attachment files: {e}"),
                Err(_) => log::warn!("Could not clean up attachment files: the worker thread failed"),
            }
        }));
    }
}
