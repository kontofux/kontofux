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
//     is read when a save actually starts. Changes made while a save runs
//     are coalesced into one follow-up save of the newest version. Taking
//     that version is cheap: the session holds the database in an `Arc`,
//     and a mutation copies it (`Arc::make_mut`) only while a save still
//     reads the previous version, so the UI thread pays for at most one
//     copy per save, never one per change.
//   - While anything is pending, the application is held
//     (`gio::Application::hold`), so closing the last window doesn't end the
//     process before the data is on disk.
//   - Outcomes are reported to the application, which shows failures with
//     their cause (see `KontofuxApplication::on_save_finished`). A failed
//     save is retried with growing delays, unless retrying can't help
//     (the file was replaced from outside).
//   - A caller that must not go on before its change is on disk (sending a
//     payment) waits for it with `Saver::flush`: a finished save settles
//     everyone waiting for its generation or an older one (a coalesced
//     newer version contains the older changes).
//
// The scheduling rules are in `SaverState`, which knows nothing about GTK
// and is unit tested; `Saver` only starts the jobs it asks for.
//
// Saving needs no password: it uses the session's cached `DatabaseKey`, so
// a save is just encoding + encryption + an atomic file write.
//
// The small, plain settings file gets the same treatment, minus waiters
// (`SettingsSaver`): no file I/O on the main thread; a failure is shown to
// the user.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_channel::oneshot;
use gettextrs::gettext;
use gtk::prelude::*;
use gtk::{gio, glib};
use kontofux_core::{Database, DatabaseError, DatabaseFile, DatabaseKey, Settings, SettingsError};

use crate::application::KontofuxApplication;

/// Scheduling state of the saver, independent of GTK so it can be unit
/// tested. Generations count changes: a save of generation `g` writes every
/// change up to `g`.
#[derive(Debug)]
pub(crate) struct SaverState<W> {
    /// Generation of the newest change.
    changed: u64,
    /// Generation of the newest version known to be on disk.
    saved: u64,
    /// Generation the running save writes.
    in_flight: Option<u64>,
    /// Whether the most recent completed save failed.
    failed: bool,
    waiters: Waiters<W>,
}

impl<W> Default for SaverState<W> {
    fn default() -> Self {
        SaverState { changed: 0, saved: 0, in_flight: None, failed: false, waiters: Waiters::default() }
    }
}

/// The outcome of a finished save, as [`SaverState::finish`] decides it.
#[derive(Debug)]
pub(crate) struct Finished<W> {
    /// Waiters this save settles, with whether their changes are on disk.
    pub(crate) settled: Vec<W>,
    /// The generation to save next (newer changes arrived meanwhile).
    pub(crate) next: Option<u64>,
}

impl<W> SaverState<W> {
    /// Records a change. Returns the generation to start saving now, if no
    /// save is running (otherwise it is coalesced into the follow-up save).
    pub(crate) fn change(&mut self) -> Option<u64> {
        self.changed += 1;
        self.start()
    }

    /// Starts saving again after a failure. `None` if a save runs already
    /// or everything is on disk.
    pub(crate) fn retry(&mut self) -> Option<u64> {
        if self.has_unsaved_changes() {
            self.start()
        } else {
            None
        }
    }

    fn start(&mut self) -> Option<u64> {
        if self.in_flight.is_some() {
            return None;
        }
        self.in_flight = Some(self.changed);
        Some(self.changed)
    }

    /// Marks the running save as finished.
    pub(crate) fn finish(&mut self, succeeded: bool) -> Finished<W> {
        debug_assert!(self.in_flight.is_some(), "finish() without a save in flight");
        let generation = self.in_flight.take().unwrap_or(self.saved);
        if succeeded {
            self.saved = self.saved.max(generation);
        }
        self.failed = !succeeded;
        let settled = self.waiters.settled_by(generation);
        let next = if self.changed > generation { self.start() } else { None };
        Finished { settled, next }
    }

    /// Registers `waiter` for everything changed so far. Returns it back
    /// with the answer if nothing is being saved: whether all changes are
    /// on disk.
    pub(crate) fn flush(&mut self, waiter: W) -> Option<(W, bool)> {
        if self.is_busy() {
            self.waiters.add(self.changed, waiter);
            None
        } else {
            Some((waiter, self.saved == self.changed))
        }
    }

    /// A new session starts from what is on disk: nothing is unsaved.
    pub(crate) fn begin_session(&mut self) {
        debug_assert!(!self.is_busy(), "a new session while a save runs");
        self.saved = self.changed;
        self.failed = false;
    }

    /// Whether a save is running.
    pub(crate) fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Whether the most recent completed save failed.
    pub(crate) fn last_failed(&self) -> bool {
        self.failed
    }

    /// Whether changes exist only in memory and no save is running.
    pub(crate) fn has_unsaved_changes(&self) -> bool {
        !self.is_busy() && self.saved < self.changed
    }

    /// Generation of the newest change.
    pub(crate) fn generation(&self) -> u64 {
        self.changed
    }
}

/// Callers waiting for their change to be written, by the generation that
/// contains it.
#[derive(Debug)]
pub(crate) struct Waiters<T> {
    waiting: Vec<(u64, T)>,
}

impl<T> Default for Waiters<T> {
    fn default() -> Self {
        Waiters { waiting: Vec::new() }
    }
}

impl<T> Waiters<T> {
    pub(crate) fn add(&mut self, generation: u64, waiter: T) {
        self.waiting.push((generation, waiter));
    }

    /// Removes and returns the waiters a finished save of `generation`
    /// settles: everyone waiting for it or an older one.
    pub(crate) fn settled_by(&mut self, generation: u64) -> Vec<T> {
        let (settled, rest) = std::mem::take(&mut self.waiting).into_iter().partition(|(g, _)| *g <= generation);
        self.waiting = rest;
        settled.into_iter().map(|(_, waiter)| waiter).collect()
    }
}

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

/// Owned by [`KontofuxApplication`]; see the module documentation.
#[derive(Default)]
pub(crate) struct Saver {
    state: RefCell<SaverState<oneshot::Sender<bool>>>,
    hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    /// Why the most recent completed save failed.
    failure: Cell<Option<SaveFailure>>,
    /// Failed saves in a row, for the retry delay.
    failed_attempts: Cell<u32>,
    retry_timer: RefCell<Option<glib::SourceId>>,
}

impl Saver {
    /// Records a change to the session database and saves it (now, or
    /// after the running save).
    pub(crate) fn changed(&self, app: &KontofuxApplication) {
        let start = self.state.borrow_mut().change();
        if let Some(generation) = start {
            self.start(app, generation);
        }
    }

    /// Saves again now after a failure (the user asked, or the retry timer
    /// fired). Does nothing if a save runs or everything is on disk.
    pub(crate) fn retry(&self, app: &KontofuxApplication) {
        self.cancel_retry();
        let start = self.state.borrow_mut().retry();
        if let Some(generation) = start {
            self.start(app, generation);
        }
    }

    /// Stops the automatic retry.
    pub(crate) fn cancel_retry(&self) {
        if let Some(timer) = self.retry_timer.take() {
            timer.remove();
        }
    }

    /// A new session starts: nothing of it is unsaved.
    pub(crate) fn begin_session(&self) {
        self.cancel_retry();
        self.state.borrow_mut().begin_session();
        self.failure.set(None);
        self.failed_attempts.set(0);
    }

    /// Whether a save is running.
    pub(crate) fn is_busy(&self) -> bool {
        self.state.borrow().is_busy()
    }

    /// Whether the newest changes failed to save and no save is running.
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

    /// Waits until everything changed so far is on disk; `false` if the
    /// save failed (the changes then exist only in memory).
    pub(crate) async fn flush(&self) -> bool {
        let (sender, receiver) = oneshot::channel();
        let immediate = self.state.borrow_mut().flush(sender);
        match immediate {
            Some((_, saved)) => saved,
            None => receiver.await.unwrap_or(false),
        }
    }

    fn start(&self, app: &KontofuxApplication, generation: u64) {
        if self.hold.borrow().is_none() {
            self.hold.replace(Some(app.hold()));
        }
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
        let Finished { settled, next } = self.state.borrow_mut().finish(result.is_ok());
        for waiter in settled {
            // A waiter that went away doesn't care.
            let _ = waiter.send(result.is_ok());
        }
        self.failure.set(result.err());
        match next {
            Some(generation) => self.start(app, generation),
            None => {
                self.hold.take();
            }
        }
        match result {
            Ok(()) => {
                self.failed_attempts.set(0);
                self.cancel_retry();
            }
            Err(failure) if failure.is_retryable() && next.is_none() => self.schedule_retry(app),
            Err(_) => {}
        }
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
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            kontofux_core::save_database(&snapshot.file, &snapshot.key, &snapshot.database)
        })
        .await;
        let result = match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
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
    fn an_idle_saver_starts_saving_a_change_immediately() {
        let mut state = SaverState::<()>::default();

        assert_eq!(state.change(), Some(1));
        assert!(state.is_busy());
        assert!(!state.has_unsaved_changes(), "a save is running");
    }

    #[test]
    fn changes_during_a_save_are_coalesced_into_one_follow_up_save_of_the_newest() {
        let mut state = SaverState::<()>::default();
        state.change();

        assert_eq!(state.change(), None);
        assert_eq!(state.change(), None);

        let first = state.finish(true);
        assert_eq!(first.next, Some(3), "the newest change is saved next");
        assert!(state.is_busy());
        let second = state.finish(true);
        assert_eq!(second.next, None);
        assert!(!state.is_busy());
        assert!(!state.has_unsaved_changes());
    }

    #[test]
    fn a_failed_save_leaves_unsaved_changes_until_a_retry_succeeds() {
        let mut state = SaverState::<()>::default();
        state.change();

        let failed = state.finish(false);
        assert_eq!(failed.next, None);
        assert!(state.last_failed());
        assert!(state.has_unsaved_changes());

        assert_eq!(state.retry(), Some(1));
        assert_eq!(state.retry(), None, "already running");
        state.finish(true);
        assert!(!state.last_failed());
        assert!(!state.has_unsaved_changes());
        assert_eq!(state.retry(), None, "nothing left to save");
    }

    #[test]
    fn save_1_fails_while_2_is_pending_and_2_succeeds() {
        let mut state = SaverState::default();
        state.change();
        state.change();
        assert_eq!(state.flush("waits for 2"), None);

        let failed = state.finish(false);
        assert!(failed.settled.is_empty(), "the waiter needs change 2");
        assert_eq!(failed.next, Some(2));
        let saved = state.finish(true);

        assert_eq!(saved.settled, ["waits for 2"]);
        assert!(!state.has_unsaved_changes(), "save 2 contains change 1");
        assert!(!state.last_failed());
    }

    #[test]
    fn a_flush_during_a_coalesced_save_waits_for_the_follow_up() {
        let mut state = SaverState::default();
        state.change();
        assert_eq!(state.flush("old"), None);
        state.change();
        assert_eq!(state.flush("new"), None);

        let first = state.finish(true);
        assert_eq!(first.settled, ["old"]);
        let second = state.finish(true);
        assert_eq!(second.settled, ["new"]);
    }

    #[test]
    fn a_failed_save_settles_its_waiters_as_not_saved() {
        let mut state = SaverState::default();
        state.change();
        assert_eq!(state.flush("waiter"), None);

        let failed = state.finish(false);

        assert_eq!(failed.settled, ["waiter"]);
        assert_eq!(state.flush("later"), Some(("later", false)), "idle with unsaved changes");
    }

    #[test]
    fn flushing_an_idle_saver_answers_at_once() {
        let mut state = SaverState::default();
        assert_eq!(state.flush(1), Some((1, true)));
        state.change();
        state.finish(true);
        assert_eq!(state.flush(2), Some((2, true)));
    }

    #[test]
    fn a_new_session_starts_without_unsaved_changes() {
        let mut state = SaverState::<()>::default();
        state.change();
        state.finish(false);
        assert!(state.has_unsaved_changes());

        state.begin_session();

        assert!(!state.has_unsaved_changes());
        assert!(!state.last_failed());
        assert_eq!(state.change(), Some(2), "generations keep counting");
    }

    #[test]
    fn a_save_settles_the_waiters_of_its_generation_and_older_ones() {
        let mut waiters = Waiters::default();
        waiters.add(1, "a");
        waiters.add(3, "b");
        waiters.add(2, "c");

        assert_eq!(waiters.settled_by(2), ["a", "c"]);
        assert!(waiters.settled_by(2).is_empty(), "settled only once");
        assert_eq!(waiters.settled_by(5), ["b"]);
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
