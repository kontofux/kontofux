/* saver.rs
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

// The application's single database saver. Every change to the session
// database is persisted through it:
//
//   - At most one save runs at a time (on a worker thread), so two saves
//     can never race each other for the file or land out of order.
//   - A change only counts a generation up (`Saver::changed`); the database
//     is read when a save actually starts. A save starts once no further
//     change came for `SAVE_DELAY` (0.75 s), at the latest `MAX_SAVE_DELAY`
//     (3 s) after the first unsaved change: a burst of edits is one save,
//     not one per edit. Changes made while a save runs are coalesced into
//     one follow-up save of the newest version, due the same way. Taking
//     that version is cheap: the session holds the database in an `Arc`,
//     and a mutation copies it (`Arc::make_mut`) only while a save still
//     reads the previous version; that copy shares every transaction with
//     it (`kontofux_core::Transactions`), so it costs little even for a
//     long history.
//   - What must not wait doesn't: `Saver::flush` (sending a payment, a
//     bank operation's checkpoint, a new password) saves at once and waits
//     for it; `Saver::hurry` (a window closing, the database locking, a
//     bank operation's results) saves at once without waiting. Either way,
//     follow-up saves then start at once too, until everything is on disk.
//     So no change is lost when Kontofux quits or locks normally; a crash
//     or power loss loses at most the changes of the last few seconds
//     (see docs/architecture.md, "Saving model").
//   - While a save runs or is due, the application is held
//     (`gio::Application::hold`), so closing the last window doesn't end the
//     process before the data is on disk. The end of the desktop session
//     ignores that: it is asked to wait (`KontofuxApplication::
//     session_ending`), and if it doesn't, `Saver::save_at_exit` saves on
//     the main thread as the last thing the process does.
//   - Outcomes are reported to the application, which shows failures with
//     their cause (see `KontofuxApplication::on_save_finished`). A failed
//     save is retried with growing delays, unless retrying can't help
//     (the file was replaced from outside).
//   - A finished save settles everyone waiting in `Saver::flush` for its
//     generation or an older one (a coalesced newer version contains the
//     older changes).
//
// The scheduling rules are in `kontofux_app::saver::SaverState`, which
// knows nothing about GTK and is unit tested; `Saver` only starts the jobs
// it asks for.
//
// Saving needs no password: it uses the session's cached `DatabaseKey`, so
// a save is just encoding + encryption + an atomic file write.
//
// The small, plain settings file gets the same treatment, minus waiters
// (`SettingsSaver`): no file I/O on the main thread; a failure is shown to
// the user.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use gettextrs::gettext;
use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_app::saver::{Finished, Flushed, Next, SaverState};
use kontofux_core::{Database, DatabaseError, DatabaseFile, DatabaseKey, Settings, SettingsError};

use crate::application::KontofuxApplication;

/// Why a save failed, as far as the user can do something about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveFailure {
    /// Something else replaced the file since this session read or wrote
    /// it; saving would overwrite that version.
    ChangedOnDisk,
    DiskFull,
    PermissionDenied,
    ReadOnly,
    Other,
}

impl SaveFailure {
    pub(crate) fn of(error: &DatabaseError) -> Self {
        match error {
            DatabaseError::ChangedOnDisk => SaveFailure::ChangedOnDisk,
            DatabaseError::Io { source, .. } => match source.kind() {
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => SaveFailure::DiskFull,
                std::io::ErrorKind::PermissionDenied => SaveFailure::PermissionDenied,
                std::io::ErrorKind::ReadOnlyFilesystem => SaveFailure::ReadOnly,
                _ => SaveFailure::Other,
            },
            _ => SaveFailure::Other,
        }
    }

    /// Whether saving again later may succeed without the user doing
    /// anything about the file.
    pub(crate) fn is_retryable(self) -> bool {
        self != SaveFailure::ChangedOnDisk
    }

    /// One line for the banner that tells the user.
    pub(crate) fn message(self) -> String {
        match self {
            SaveFailure::ChangedOnDisk => gettext("Changes not saved: the database file was replaced outside Kontofux"),
            SaveFailure::DiskFull => gettext("Changes not saved: the disk is full"),
            SaveFailure::PermissionDenied => {
                gettext("Changes not saved: Kontofux may not write to the database folder")
            }
            SaveFailure::ReadOnly => gettext("Changes not saved: the disk is read-only"),
            SaveFailure::Other => gettext("Your latest changes could not be saved"),
        }
    }
}

/// How long to wait before retrying after the `attempt`-th failed save in a
/// row (counting from 0): 5 seconds, doubling up to 5 minutes.
pub(crate) fn retry_delay(attempt: u32) -> Duration {
    const FIRST: u64 = 5;
    const MAX: u64 = 5 * 60;
    Duration::from_secs(FIRST.saturating_mul(1u64.checked_shl(attempt).unwrap_or(u64::MAX)).min(MAX))
}

/// Everything a worker thread needs to write one version of the database.
pub(crate) struct Snapshot {
    pub(crate) file: Arc<DatabaseFile>,
    pub(crate) key: Arc<DatabaseKey>,
    pub(crate) database: Arc<Database>,
}

/// Keeps the last save at exit from meeting the worker thread's: they run
/// one after the other, and once the last one ran, a save that didn't start
/// yet is dropped instead of replacing the newest version with an older one.
#[derive(Debug, Default, Clone)]
struct SaveGate {
    /// Whether the last save ran.
    closed: Arc<Mutex<bool>>,
}

impl SaveGate {
    /// Runs `save` unless the last save ran already.
    fn save<R>(&self, save: impl FnOnce() -> R) -> Option<R> {
        let closed = self.lock();
        (!*closed).then(save)
    }

    /// Runs `save` once a running one has ended, and none after it.
    fn last_save<R>(&self, save: impl FnOnce() -> R) -> R {
        let mut closed = self.lock();
        *closed = true;
        save()
    }

    /// A save that panicked leaves nothing inconsistent here.
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.closed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Owned by [`KontofuxApplication`]; see the module documentation.
#[derive(Default)]
pub(crate) struct Saver {
    state: RefCell<SaverState<oneshot::Sender<bool>>>,
    gate: SaveGate,
    hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    /// Why the most recent completed save failed.
    failure: Cell<Option<SaveFailure>>,
    /// Failed saves in a row, for the retry delay.
    failed_attempts: Cell<u32>,
    retry_timer: RefCell<Option<glib::SourceId>>,
    /// Wakes the saver when a due save is to start ([`Next::WakeAt`]).
    due_timer: RefCell<Option<glib::SourceId>>,
}

impl Saver {
    /// Records a change to the session database; it is saved shortly (see
    /// [`SAVE_DELAY`](kontofux_app::saver::SAVE_DELAY)).
    pub(crate) fn changed(&self, app: &KontofuxApplication) {
        let next = self.state.borrow_mut().change(Instant::now());
        self.follow(app, next);
    }

    /// Saves the pending changes now instead of waiting for further ones,
    /// and what changes until everything is on disk: before a window
    /// closes or the database locks, and after a bank operation's results
    /// came in.
    pub(crate) fn hurry(&self, app: &KontofuxApplication) {
        let next = self.state.borrow_mut().hurry(Instant::now());
        self.follow(app, next);
    }

    /// Saves again now after a failure (the user asked, or the retry timer
    /// fired). Does nothing if everything is on disk; if a save runs, what
    /// it doesn't cover is saved right after it.
    pub(crate) fn retry(&self, app: &KontofuxApplication) {
        self.cancel_retry();
        let next = self.state.borrow_mut().retry(Instant::now());
        self.follow(app, next);
    }

    /// Saves what a running or due save was to write, blocking until it is
    /// on disk: only as the last thing the process does, when nothing else
    /// will run any more.
    pub(crate) fn save_at_exit(&self, app: &KontofuxApplication) {
        let Some(Snapshot { file, key, database }) = app.save_snapshot() else { return };
        match self.gate.last_save(|| kontofux_core::save_database(&file, &key, &database)) {
            Ok(()) => log::info!("Saved the latest changes while quitting"),
            Err(e) => log::error!("Failed to save the latest changes while quitting: {e}"),
        }
    }

    /// Stops the timers: the automatic retry and a due save's wake-up.
    pub(crate) fn cancel_timers(&self) {
        self.cancel_retry();
        if let Some(timer) = self.due_timer.take() {
            timer.remove();
        }
    }

    fn cancel_retry(&self) {
        if let Some(timer) = self.retry_timer.take() {
            timer.remove();
        }
    }

    /// A new session starts: nothing of it is unsaved.
    pub(crate) fn begin_session(&self) {
        self.cancel_timers();
        self.state.borrow_mut().begin_session();
        self.failure.set(None);
        self.failed_attempts.set(0);
    }

    /// Whether a save runs or is due.
    pub(crate) fn is_busy(&self) -> bool {
        self.state.borrow().is_busy()
    }

    /// Whether the newest changes failed to save and no save runs or is
    /// due.
    pub(crate) fn has_unsaved_changes(&self) -> bool {
        self.state.borrow().has_unsaved_changes()
    }

    /// Why the most recent save failed, if it did.
    pub(crate) fn failure(&self) -> Option<SaveFailure> {
        if self.state.borrow().last_failed() {
            self.failure.get()
        } else {
            None
        }
    }

    /// Generation of the newest change; it moves with every change.
    pub(crate) fn generation(&self) -> u64 {
        self.state.borrow().generation()
    }

    /// Saves everything changed so far now and waits until it is on disk;
    /// `false` if the save failed (the changes then exist only in memory).
    /// For whatever relies on the file being current (sending a payment, a
    /// bank operation's checkpoint, a new password).
    pub(crate) async fn flush(&self, app: &KontofuxApplication) -> bool {
        let (sender, receiver) = oneshot::channel();
        let flushed = self.state.borrow_mut().flush(sender, Instant::now());
        match flushed {
            Flushed::Now(_, saved) => saved,
            Flushed::Later(next) => {
                self.follow(app, next);
                receiver.await.unwrap_or(false)
            }
        }
    }

    /// Carries out what the state decided, and holds the application
    /// while a save runs or is due, so the process can't end first.
    fn follow(&self, app: &KontofuxApplication, next: Next) {
        match next {
            Next::Nothing => {}
            Next::Save(generation) => {
                if let Some(timer) = self.due_timer.take() {
                    timer.remove();
                }
                self.start(app, generation);
            }
            Next::WakeAt(at) => self.wake_at(app, at),
        }
        if !self.is_busy() {
            self.hold.take();
        } else if self.hold.borrow().is_none() {
            self.hold.replace(Some(app.hold()));
        }
    }

    /// Asks the state again at `at`. A timer already set is at or before
    /// `at` (due times only move later) and asks again itself.
    fn wake_at(&self, app: &KontofuxApplication, at: Instant) {
        if self.due_timer.borrow().is_some() {
            return;
        }
        let app = app.downgrade();
        let timer = glib::timeout_add_local_once(at.saturating_duration_since(Instant::now()), move || {
            if let Some(app) = app.upgrade() {
                let saver = app.saver();
                // The timer is spent; forget it before asking again.
                saver.due_timer.take();
                let next = saver.state.borrow_mut().tick(Instant::now());
                saver.follow(&app, next);
            }
        });
        self.due_timer.replace(Some(timer));
    }

    fn start(&self, app: &KontofuxApplication, generation: u64) {
        match app.save_snapshot() {
            Some(snapshot) => spawn_save(app, generation, snapshot),
            None => {
                // Not reachable: a change needs a session, and the session
                // only ends once everything is saved. Reported as a failure
                // rather than as saved.
                log::error!("No database session to save");
                self.finished(app, Err(SaveFailure::Other));
            }
        }
    }

    fn finished(&self, app: &KontofuxApplication, result: Result<(), SaveFailure>) {
        let Finished { settled, next } = self.state.borrow_mut().finish(result.is_ok(), Instant::now());
        for waiter in settled {
            // A waiter that went away doesn't care.
            let _ = waiter.send(result.is_ok());
        }
        self.failure.set(result.err());
        match result {
            Ok(()) => {
                self.failed_attempts.set(0);
                self.cancel_retry();
            }
            Err(failure) if failure.is_retryable() && next == Next::Nothing => self.schedule_retry(app),
            Err(_) => {}
        }
        self.follow(app, next);
        app.on_save_finished(result.is_ok());
    }

    fn schedule_retry(&self, app: &KontofuxApplication) {
        self.cancel_retry();
        let attempt = self.failed_attempts.get();
        self.failed_attempts.set(attempt.saturating_add(1));
        let app = app.downgrade();
        let timer = glib::timeout_add_local_once(retry_delay(attempt), move || {
            if let Some(app) = app.upgrade() {
                // The timer is spent; forget it before retrying.
                app.saver().retry_timer.take();
                app.saver().retry(&app);
            }
        });
        self.retry_timer.replace(Some(timer));
    }
}

/// Writes the settings file in the background: one write at a time, only
/// the newest settings once it finishes; the application is held
/// meanwhile. Failures are reported to the application; the settings then
/// stay in effect for this run only.
#[derive(Default)]
pub(crate) struct SettingsSaver {
    in_flight: Cell<bool>,
    pending: RefCell<Option<(PathBuf, Settings)>>,
    hold: RefCell<Option<gio::ApplicationHoldGuard>>,
}

impl SettingsSaver {
    /// Schedules `settings` to be written to `path`.
    pub(crate) fn submit(&self, app: &KontofuxApplication, path: PathBuf, settings: Settings) {
        if self.in_flight.replace(true) {
            self.pending.replace(Some((path, settings)));
            return;
        }
        if self.hold.borrow().is_none() {
            self.hold.replace(Some(app.hold()));
        }
        spawn_settings_save(app, (path, settings));
    }

    fn finished(&self, app: &KontofuxApplication, result: Result<(), String>) {
        let next = self.pending.take();
        match next {
            Some(job) => spawn_settings_save(app, job),
            None => {
                self.in_flight.set(false);
                self.hold.take();
            }
        }
        if let Err(e) = result {
            log::error!("Failed to save settings: {e}");
            app.on_settings_save_failed();
        }
    }
}

fn spawn_settings_save(app: &KontofuxApplication, (path, settings): (PathBuf, Settings)) {
    let app = app.clone();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || kontofux_core::save_settings(&path, &settings))
            .await
            .map_err(|_| "the settings worker thread panicked".to_string())
            .and_then(|saved| saved.map_err(|e: SettingsError| e.to_string()));
        app.settings_saver().finished(&app, result);
    });
}

fn spawn_save(app: &KontofuxApplication, generation: u64, snapshot: Snapshot) {
    // A strong reference is fine: the application object lives until the
    // process exits, and the hold guard keeps that from happening first.
    let app = app.clone();
    let gate = app.saver().gate.clone();
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            gate.save(|| kontofux_core::save_database(&snapshot.file, &snapshot.key, &snapshot.database))
        })
        .await;
        let result = match result {
            Ok(Some(Ok(()))) => Ok(()),
            // The process is ending: nobody is left to tell.
            Ok(None) => Err(SaveFailure::Other),
            Ok(Some(Err(e))) => {
                // The message contains no database content.
                log::error!("Failed to save database (change {generation}): {e}");
                Err(SaveFailure::of(&e))
            }
            Err(_) => {
                log::error!("Failed to save database (change {generation}): the save worker thread panicked");
                Err(SaveFailure::Other)
            }
        };
        app.saver().finished(&app, result);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_save_runs_after_the_last_one() {
        let gate = SaveGate::default();
        assert_eq!(gate.save(|| "a worker's"), Some("a worker's"));

        assert_eq!(gate.last_save(|| "the newest"), "the newest");

        assert_eq!(gate.save(|| "an older version"), None);
    }

    #[test]
    fn the_last_save_waits_for_a_running_one() {
        let gate = SaveGate::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (started, running) = std::sync::mpsc::channel();
        let worker = {
            let (gate, order) = (gate.clone(), Arc::clone(&order));
            std::thread::spawn(move || {
                gate.save(|| {
                    started.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                    order.lock().unwrap().push("running");
                })
            })
        };
        running.recv().unwrap();

        gate.last_save(|| order.lock().unwrap().push("last"));

        worker.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["running", "last"]);
    }

    #[test]
    fn save_failures_name_their_cause() {
        use kontofux_core::IoAction;
        let io = |kind| DatabaseError::Io { action: IoAction::Write, source: std::io::Error::from(kind) };

        assert_eq!(SaveFailure::of(&DatabaseError::ChangedOnDisk), SaveFailure::ChangedOnDisk);
        assert_eq!(SaveFailure::of(&io(std::io::ErrorKind::StorageFull)), SaveFailure::DiskFull);
        assert_eq!(SaveFailure::of(&io(std::io::ErrorKind::PermissionDenied)), SaveFailure::PermissionDenied);
        assert_eq!(SaveFailure::of(&io(std::io::ErrorKind::ReadOnlyFilesystem)), SaveFailure::ReadOnly);
        assert_eq!(SaveFailure::of(&io(std::io::ErrorKind::Interrupted)), SaveFailure::Other);
        assert_eq!(SaveFailure::of(&DatabaseError::Encryption), SaveFailure::Other);
        assert!(!SaveFailure::ChangedOnDisk.is_retryable(), "saving again would hit the same refusal");
        assert!(SaveFailure::DiskFull.is_retryable());
        let messages = [
            SaveFailure::ChangedOnDisk,
            SaveFailure::DiskFull,
            SaveFailure::PermissionDenied,
            SaveFailure::ReadOnly,
            SaveFailure::Other,
        ]
        .map(SaveFailure::message);
        for (i, a) in messages.iter().enumerate() {
            assert!(messages[i + 1..].iter().all(|b| a != b), "{a}");
        }
    }

    #[test]
    fn retries_back_off_up_to_five_minutes() {
        assert_eq!(retry_delay(0), Duration::from_secs(5));
        assert_eq!(retry_delay(1), Duration::from_secs(10));
        assert_eq!(retry_delay(3), Duration::from_secs(40));
        assert_eq!(retry_delay(7), Duration::from_secs(300));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(300));
    }
}
