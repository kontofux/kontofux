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

// Unlocking and creating the database, and changing its password. Each
// runs the deliberately slow password key derivation on a worker thread.
// Passwords arrive in zeroize-on-drop memory and are moved into the
// worker, never copied; only the unlocked data key is kept.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use kontofux_core::{BlobId, DatabaseError, DatabaseKey, UnlockedDatabase};
use zeroize::Zeroizing;

use super::App;
use crate::change::Change;
use crate::password_dialog::{ChangePasswordError, PasswordChanged};
use crate::session::Session;
use crate::unlock_page::{CreateError, UnlockError};
use crate::worker;

/// A database was unlocked or created, and its session started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unlocked {
    /// Payments the app stopped sending last time: their outcome is
    /// unknown, they are never resent; the user has to be told.
    pub interrupted_payments: usize,
}

impl App {
    /// Unlocks the database with `password` and starts its session
    /// (observers hear [`super::AppObserver::session_started`]).
    pub fn unlock(&self, password: Zeroizing<String>) -> impl Future<Output = Result<Unlocked, UnlockError>> + 'static {
        let app = self.clone();
        async move {
            let path = app.dirs().database_path();
            let opened = worker::run("kontofux-unlock", move || kontofux_core::open_database(&path, &password)).await;
            match opened {
                Ok(Ok(unlocked)) => Ok(app.start_session(unlocked)),
                Ok(Err(e)) => {
                    log::warn!("Failed to unlock database: {e}");
                    Err(UnlockError::of(&e, &app.dirs().database_path()))
                }
                Err(_) => {
                    log::error!("Failed to unlock database: the worker thread panicked");
                    Err(UnlockError::Failed)
                }
            }
        }
    }

    /// Creates the database, encrypted with `password` (in dev mode with
    /// demo data up to today), and starts its session. The caller checked
    /// the password (`unlock_page::validate_new_password`, and asked about
    /// a weak one).
    pub fn create(&self, password: Zeroizing<String>) -> impl Future<Output = Result<Unlocked, CreateError>> + 'static {
        let app = self.clone();
        async move {
            let path = app.dirs().database_path();
            // Demo data (dev mode only) ends today.
            let demo_data_until = crate::dev_mode::is_dev_mode().then(crate::dates::today);
            let created = worker::run("kontofux-create", move || {
                kontofux_core::create_database(&path, &password, demo_data_until)
            })
            .await;
            match created {
                Ok(Ok(unlocked)) => Ok(app.start_session(unlocked)),
                Ok(Err(DatabaseError::Locked)) => Err(CreateError::AlreadyOpen),
                Ok(Err(e)) => {
                    log::error!("Failed to create database: {e}");
                    Err(CreateError::Failed)
                }
                Err(_) => {
                    log::error!("Failed to create database: the worker thread panicked");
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
                    log::error!("Could not change the password: the key derivation worker panicked");
                    return Err(ChangePasswordError::Failed);
                }
            };
            if !app.replace_session_key(Arc::new(new_key)) {
                return Err(ChangePasswordError::Locked);
            }
            let saved = app.flush().await;
            Ok(if saved { PasswordChanged::Saved } else { PasswordChanged::NotSavedYet })
        }
    }

    /// Makes the just-opened database the session: the saver, the
    /// analysis and the inactivity check begin, observers show it; then
    /// what the last run left behind is cleaned up.
    fn start_session(&self, unlocked: UnlockedDatabase) -> Unlocked {
        let referenced = unlocked.database.referenced_blobs();
        self.0.session.replace(Some(Session {
            database: Arc::new(unlocked.database),
            key: Arc::new(unlocked.key),
            file: Arc::new(unlocked.file),
        }));
        self.0.saver.begin_session(self);
        self.0.analysis.begin_session(self);
        self.0.idle.start(self);
        self.0.observers.tell(|observer| observer.session_started());
        // Payments the app stopped sending last time: their outcome is
        // unknown, never resent.
        let interrupted = self.try_mutate(Change::Hidden, |db| {
            let recovered = db.recover_interrupted_payments(kontofux_core::Timestamp::now());
            if recovered.is_empty() {
                Err(())
            } else {
                Ok(recovered.len())
            }
        });
        // Logins a bank setup left behind when the app stopped before it
        // finished: nothing refers to them any more.
        let unused =
            self.try_mutate(Change::Hidden, |db| match kontofux_banking_app::login_states::remove_unused(db) {
                0 => Err(()),
                removed => Ok(removed),
            });
        if let Some(Ok(removed)) = unused {
            log::info!("Removed {removed} bank login(s) no connection uses");
        }
        self.collect_attachment_garbage(referenced);
        Unlocked { interrupted_payments: interrupted.and_then(Result::ok).unwrap_or(0) }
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
    /// worker thread. Only old ones: a statement stored while this runs is
    /// not in `referenced`; see `kontofux_core::BlobStore::collect_garbage`.
    fn collect_attachment_garbage(&self, referenced: HashSet<BlobId>) {
        let store = self.dirs().attachment_store();
        let collecting = worker::run("kontofux-attachments", move || {
            store.collect_garbage(&referenced, std::time::SystemTime::now())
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
                Err(_) => log::warn!("Could not clean up attachment files: worker thread panicked"),
            }
        }));
    }
}
