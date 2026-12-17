/* saver.rs
 *
 * Copyright 2026 Niklas Hoffmann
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
//   - While a save runs or is due, the process is kept alive
//     (`Host::keep_alive`), so closing the last window doesn't end it
//     before the data is on disk. The end of the desktop session ignores
//     that: it is asked to wait (`App::session_ending`), and if it doesn't,
//     `Saver::save_at_exit` saves on the UI thread as the last thing the
//     process does (`App::shutdown`).
//   - Outcomes are reported to the application, which tells its observers
//     (`AppObserver::save_finished`); they show failures with their cause.
//     A failed save is retried with growing delays, unless retrying can't
//     help (the file was replaced from outside).
//   - A finished save settles everyone waiting in `Saver::flush` for its
//     generation or an older one (a coalesced newer version contains the
//     older changes).
//
// The scheduling rules are `SaverState`, which knows nothing of threads or
// the clock (every call is told the time) and is unit tested; `Saver` only
// starts the jobs it asks for, with the host's timers and clock.
//
// Saving needs no password: it uses the session's cached `DatabaseKey`, so
// a save is just encoding + encryption + an atomic file write.
//
// The small, plain settings file gets the same treatment, minus waiters
// (`SettingsSaver`): no file I/O on the UI thread; a failure is shown to
// the user.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use kontofux_core::{Database, DatabaseError, DatabaseFile, DatabaseKey, Settings};

use crate::application::{App, Notice};
use crate::host::{KeepAlive, TimerId};
use crate::message::{Question, UserMessage};
use crate::worker;

use crate::i18n::gettext;

/// How long a change waits for further changes before it is saved: a
/// burst of edits (reviewing one transaction after another) becomes one
/// save. Short enough that a crash loses little (see the module
/// documentation).
pub const SAVE_DELAY: Duration = Duration::from_millis(750);

/// The longest a change waits for its save while further changes keep
/// arriving: a long burst still saves every few seconds.
pub const MAX_SAVE_DELAY: Duration = Duration::from_secs(3);

/// Scheduling state of the saver, independent of GTK (and of the clock:
/// every call that depends on time is told the time) so it can be unit
/// tested. Generations count changes: a save of generation `g` writes every
/// change up to `g`.
#[derive(Debug)]
pub struct SaverState<W> {
    /// Generation of the newest change.
    changed: u64,
    /// Generation of the newest version known to be on disk.
    saved: u64,
    /// Generation the running save writes.
    in_flight: Option<u64>,
    /// Changes no save has started for yet wait until this is due.
    due: Option<Due>,
    /// Someone waits for everything to be saved (a flush, a window closing,
    /// the database locking): saves start without waiting until it is.
    urgent: bool,
    /// Whether the most recent completed save failed.
    failed: bool,
    waiters: Waiters<W>,
}

impl<W> Default for SaverState<W> {
    fn default() -> Self {
        SaverState {
            changed: 0,
            saved: 0,
            in_flight: None,
            due: None,
            urgent: false,
            failed: false,
            waiters: Waiters::default(),
        }
    }
}

/// When the changes no save has started for yet were made.
#[derive(Debug, Clone, Copy)]
struct Due {
    first: Instant,
    last: Instant,
}

impl Due {
    /// When their save starts: once no change came for [`SAVE_DELAY`], at
    /// the latest [`MAX_SAVE_DELAY`] after the first.
    fn at(self) -> Instant {
        (self.last + SAVE_DELAY).min(self.first + MAX_SAVE_DELAY)
    }
}

/// What the saver does next, as [`SaverState`] decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Nothing to start now (a save runs, everything is on disk, or a
    /// failed save waits for its retry).
    Nothing,
    /// Start saving this generation now.
    Save(u64),
    /// Ask again ([`SaverState::tick`]) at this time.
    WakeAt(Instant),
}

/// The outcome of a finished save, as [`SaverState::finish`] decides it.
#[derive(Debug)]
pub struct Finished<W> {
    /// Waiters this save settles, with whether their changes are on disk.
    pub settled: Vec<W>,
    /// What to do about the changes that arrived meanwhile.
    pub next: Next,
}

/// The answer to [`SaverState::flush`].
#[derive(Debug, PartialEq, Eq)]
pub enum Flushed<W> {
    /// Nothing is being saved: the waiter back, with whether every change
    /// is on disk.
    Now(W, bool),
    /// The waiter is settled by a later [`SaverState::finish`].
    Later(Next),
}

impl<W> SaverState<W> {
    /// Records a change made at `now`; it is saved once no further change
    /// came for a moment (see [`SAVE_DELAY`]).
    pub fn change(&mut self, now: Instant) -> Next {
        self.changed += 1;
        let first = self.due.map_or(now, |due| due.first);
        self.due = Some(Due { first, last: now });
        self.next(now)
    }

    /// The time asked for by [`Next::WakeAt`] has come.
    pub fn tick(&mut self, now: Instant) -> Next {
        self.next(now)
    }

    /// Saves pending changes without waiting any longer, and those that
    /// arrive until everything is on disk (a window closes, the database
    /// locks, a bank operation's results came in). Doesn't retry a failed
    /// save with nothing new to save: that is [`Self::retry`].
    pub fn hurry(&mut self, now: Instant) -> Next {
        if self.is_busy() {
            self.urgent = true;
        }
        self.next(now)
    }

    /// Saves everything not on disk now, also after a failure. `Nothing`
    /// if a save runs already (what it doesn't cover follows at once) or
    /// everything is on disk.
    pub fn retry(&mut self, now: Instant) -> Next {
        self.urgent = true;
        self.next(now)
    }

    /// Marks the running save as finished at `now`.
    pub fn finish(&mut self, succeeded: bool, now: Instant) -> Finished<W> {
        debug_assert!(self.in_flight.is_some(), "finish() without a save in flight");
        let generation = self.in_flight.take().unwrap_or(self.saved);
        if succeeded {
            self.saved = self.saved.max(generation);
        } else if self.due.is_none() {
            // Saving the same version again right away would fail the
            // same way: that is for the retry timer or the user.
            self.urgent = false;
        }
        self.failed = !succeeded;
        let settled = self.waiters.settled_by(generation);
        Finished { settled, next: self.next(now) }
    }

    /// Registers `waiter` for everything changed so far, and saves it
    /// without waiting any longer.
    pub fn flush(&mut self, waiter: W, now: Instant) -> Flushed<W> {
        if !self.is_busy() {
            return Flushed::Now(waiter, self.saved == self.changed);
        }
        self.waiters.add(self.changed, waiter);
        self.urgent = true;
        Flushed::Later(self.next(now))
    }

    /// Starts the save that is due, if any.
    fn next(&mut self, now: Instant) -> Next {
        if self.in_flight.is_some() {
            return Next::Nothing;
        }
        if self.saved >= self.changed {
            self.urgent = false;
            self.due = None;
            return Next::Nothing;
        }
        let due_at = self.due.map(Due::at);
        if self.urgent || due_at.is_some_and(|at| at <= now) {
            self.due = None;
            self.in_flight = Some(self.changed);
            Next::Save(self.changed)
        } else {
            due_at.map_or(Next::Nothing, Next::WakeAt)
        }
    }

    /// A new session starts from what is on disk: nothing is unsaved.
    pub fn begin_session(&mut self) {
        debug_assert!(!self.is_busy(), "a new session while a save runs or is due");
        self.saved = self.changed;
        self.due = None;
        self.urgent = false;
        self.failed = false;
    }

    /// Whether a save runs or is due: the newest changes are on their way
    /// to the disk.
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some() || self.due.is_some()
    }

    /// Whether the most recent completed save failed.
    pub fn last_failed(&self) -> bool {
        self.failed
    }

    /// Whether changes exist only in memory and no save runs or is due
    /// (the last one failed).
    pub fn has_unsaved_changes(&self) -> bool {
        !self.is_busy() && self.saved < self.changed
    }

    /// Whether every change is on disk: none is unsaved, and no save runs
    /// or is due.
    pub fn all_saved(&self) -> bool {
        !self.is_busy() && self.saved >= self.changed
    }

    /// Generation of the newest change.
    pub fn generation(&self) -> u64 {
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
pub enum SaveFailure {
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

    /// What the user is offered to do about it.
    pub fn remedy(self) -> SaveRemedy {
        match self {
            SaveFailure::ChangedOnDisk => SaveRemedy::KeepMyVersion,
            _ => SaveRemedy::TryAgain,
        }
    }

    /// One line for the banner that tells the user.
    pub fn message(self) -> UserMessage {
        UserMessage::text(match self {
            SaveFailure::ChangedOnDisk => gettext("Changes not saved: the database file was replaced outside Kontofux"),
            SaveFailure::DiskFull => gettext("Changes not saved: the disk is full"),
            SaveFailure::PermissionDenied => {
                gettext("Changes not saved: Kontofux may not write to the database folder")
            }
            SaveFailure::ReadOnly => gettext("Changes not saved: the disk is read-only"),
            SaveFailure::Other => gettext("Your latest changes could not be saved"),
        })
    }
}

/// What the user can do about a failed save, offered with the failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRemedy {
    /// Save again ([`crate::application::App::retry_save`]).
    TryAgain,
    /// Save over the file replaced from outside, keeping that one as a
    /// backup ([`crate::application::App::keep_my_version`]; ask first with
    /// [`keep_my_version_question`] where the user didn't see why).
    KeepMyVersion,
}

impl SaveRemedy {
    /// The label of the banner's button (no mnemonic).
    pub fn banner_label(self) -> String {
        match self {
            SaveRemedy::TryAgain => gettext("Try Again"),
            SaveRemedy::KeepMyVersion => gettext("Keep My Version…"),
        }
    }

    /// The label of an alert's response (with a mnemonic); "Keep My
    /// Version…" asks first.
    pub fn response_label(self) -> String {
        match self {
            SaveRemedy::TryAgain => gettext("_Try Again"),
            SaveRemedy::KeepMyVersion => gettext("_Keep My Version…"),
        }
    }
}

/// Asks before the session's version is saved over a database file that
/// was replaced from outside.
pub fn keep_my_version_question() -> Question {
    Question {
        message: UserMessage::alert(
            gettext("Keep Your Version?"),
            gettext(
                "Another program replaced the database file. Your version is saved over it; the other version is kept as a backup, so nothing is lost.",
            ),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Keep My Version"),
        destructive: false,
    }
}

/// Why "Keep My Version" did nothing ([`crate::application::App::keep_my_version`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepMyVersionError {
    /// The database is locked.
    Locked,
    /// The other version could not be kept (logged): it was not saved over.
    Failed,
}

impl KeepMyVersionError {
    pub fn message(self) -> UserMessage {
        match self {
            KeepMyVersionError::Locked => {
                UserMessage::text(gettext("Your version was not saved: the database is locked"))
            }
            KeepMyVersionError::Failed => UserMessage::alert(
                gettext("Your Version Was Not Saved"),
                gettext(
                    "The other version of the database file could not be kept as a backup, so Kontofux did not save over it.",
                ),
            ),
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

/// Everything a worker thread needs to write one version of the database.
pub(crate) struct Snapshot {
    pub(crate) file: Arc<DatabaseFile>,
    pub(crate) key: Arc<DatabaseKey>,
    pub(crate) database: Arc<Database>,
}

/// Owned by [`App`]; see the module documentation.
#[derive(Default)]
pub(crate) struct Saver {
    state: RefCell<SaverState<oneshot::Sender<bool>>>,
    gate: SaveGate,
    keep_alive: RefCell<Option<KeepAlive>>,
    /// Why the most recent completed save failed.
    failure: Cell<Option<SaveFailure>>,
    /// Failed saves in a row, for the retry delay.
    failed_attempts: Cell<u32>,
    retry_timer: Cell<Option<TimerId>>,
    /// Wakes the saver when a due save is to start ([`Next::WakeAt`]).
    due_timer: Cell<Option<TimerId>>,
}

impl Saver {
    /// Records a change to the session database; it is saved shortly (see
    /// [`SAVE_DELAY`]).
    pub(crate) fn changed(&self, app: &App) {
        let next = self.state.borrow_mut().change(app.host().now());
        self.follow(app, next);
    }

    /// Saves the pending changes now instead of waiting for further ones,
    /// and what changes until everything is on disk: before a window
    /// closes or the database locks, and after a bank operation's results
    /// came in.
    pub(crate) fn hurry(&self, app: &App) {
        let next = self.state.borrow_mut().hurry(app.host().now());
        self.follow(app, next);
    }

    /// Saves again now after a failure (the user asked, or the retry timer
    /// fired). Does nothing if everything is on disk; if a save runs, what
    /// it doesn't cover is saved right after it.
    pub(crate) fn retry(&self, app: &App) {
        self.cancel_retry(app);
        let next = self.state.borrow_mut().retry(app.host().now());
        self.follow(app, next);
    }

    /// Saves what a running or due save was to write, blocking until it is
    /// on disk: only as the last thing the process does, when nothing else
    /// will run any more.
    pub(crate) fn save_at_exit(&self, app: &App) {
        let Some(Snapshot { file, key, database }) = app.save_snapshot() else { return };
        match self.gate.last_save(|| kontofux_core::save_database(&file, &key, &database)) {
            Ok(_) => log::info!("Saved the latest changes while quitting"),
            Err(e) => log::error!("Failed to save the latest changes while quitting: {e}"),
        }
    }

    /// Stops the timers: the automatic retry and a due save's wake-up.
    pub(crate) fn cancel_timers(&self, app: &App) {
        self.cancel_retry(app);
        if let Some(timer) = self.due_timer.take() {
            app.host().cancel(timer);
        }
    }

    fn cancel_retry(&self, app: &App) {
        if let Some(timer) = self.retry_timer.take() {
            app.host().cancel(timer);
        }
    }

    /// A new session starts: nothing of it is unsaved.
    pub(crate) fn begin_session(&self, app: &App) {
        self.cancel_timers(app);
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

    /// Whether every change is on disk (see [`SaverState::all_saved`]).
    pub(crate) fn all_saved(&self) -> bool {
        self.state.borrow().all_saved()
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

    /// Saves everything changed so far now; the result says once it is on
    /// disk, `false` if the save failed (the changes then exist only in
    /// memory). For whatever relies on the file being current (sending a
    /// payment, a bank operation's checkpoint, a new password).
    pub(crate) fn flush(&self, app: &App) -> impl Future<Output = bool> + 'static {
        let (sender, receiver) = oneshot::channel();
        let flushed = self.state.borrow_mut().flush(sender, app.host().now());
        let saved_now = match flushed {
            Flushed::Now(_, saved) => Some(saved),
            Flushed::Later(next) => {
                self.follow(app, next);
                None
            }
        };
        async move {
            match saved_now {
                Some(saved) => saved,
                None => receiver.await.unwrap_or(false),
            }
        }
    }

    /// Carries out what the state decided, and keeps the process alive
    /// while a save runs or is due, so it can't end first.
    fn follow(&self, app: &App, next: Next) {
        match next {
            Next::Nothing => {}
            Next::Save(generation) => {
                if let Some(timer) = self.due_timer.take() {
                    app.host().cancel(timer);
                }
                self.start(app, generation);
            }
            Next::WakeAt(at) => self.wake_at(app, at),
        }
        if !self.is_busy() {
            self.keep_alive.take();
        } else if self.keep_alive.borrow().is_none() {
            let keep_alive = app.host().keep_alive();
            self.keep_alive.replace(Some(keep_alive));
        }
    }

    /// Asks the state again at `at`. A timer already set is at or before
    /// `at` (due times only move later) and asks again itself.
    fn wake_at(&self, app: &App, at: Instant) {
        if self.due_timer.get().is_some() {
            return;
        }
        let weak = app.downgrade();
        let delay = at.saturating_duration_since(app.host().now());
        let timer = app.host().call_later(
            delay,
            Box::new(move || {
                if let Some(app) = weak.upgrade() {
                    let saver = app.saver();
                    // The timer is spent; forget it before asking again.
                    saver.due_timer.take();
                    let next = saver.state.borrow_mut().tick(app.host().now());
                    saver.follow(&app, next);
                }
            }),
        );
        self.due_timer.set(Some(timer));
    }

    fn start(&self, app: &App, generation: u64) {
        match app.save_snapshot() {
            Some(snapshot) => self.spawn_save(app, generation, snapshot),
            None => {
                // Not reachable: a change needs a session, and the session
                // only ends once everything is saved. Reported as a failure
                // rather than as saved.
                log::error!("No database session to save");
                self.finished(app, Err(SaveFailure::Other));
            }
        }
    }

    fn spawn_save(&self, app: &App, generation: u64, snapshot: Snapshot) {
        let gate = self.gate.clone();
        let saving = worker::run("kontofux-save", move || {
            gate.save(|| kontofux_core::save_database(&snapshot.file, &snapshot.key, &snapshot.database))
        });
        // A strong reference is fine: the application lives until the
        // process exits, and the keep-alive keeps that from happening first.
        let app = app.clone();
        let host = app.host_rc();
        host.spawn(Box::pin(async move {
            let result = match saving.await {
                Ok(Some(Ok(report))) => {
                    // Best effort: the save itself succeeded.
                    if let Some(Err(error)) = report.automatic_backup {
                        app.backup_not_made(error);
                    }
                    Ok(())
                }
                // The process is ending: nobody is left to tell.
                Ok(None) => Err(SaveFailure::Other),
                Ok(Some(Err(e))) => {
                    // The message contains no database content.
                    log::error!("Failed to save database (change {generation}): {e}");
                    Err(SaveFailure::of(&e))
                }
                Err(_) => {
                    log::error!("Failed to save database (change {generation}): the save worker thread failed");
                    Err(SaveFailure::Other)
                }
            };
            app.saver().finished(&app, result);
        }));
    }

    fn finished(&self, app: &App, result: Result<(), SaveFailure>) {
        let Finished { settled, next } = self.state.borrow_mut().finish(result.is_ok(), app.host().now());
        for waiter in settled {
            // A waiter that went away doesn't care.
            let _ = waiter.send(result.is_ok());
        }
        self.failure.set(result.err());
        match result {
            Ok(()) => {
                self.failed_attempts.set(0);
                self.cancel_retry(app);
            }
            Err(failure) if failure.is_retryable() && next == Next::Nothing => self.schedule_retry(app),
            Err(_) => {}
        }
        self.follow(app, next);
        app.save_finished(result.is_ok());
    }

    fn schedule_retry(&self, app: &App) {
        self.cancel_retry(app);
        let attempt = self.failed_attempts.get();
        self.failed_attempts.set(attempt.saturating_add(1));
        let weak = app.downgrade();
        let timer = app.host().call_later(
            retry_delay(attempt),
            Box::new(move || {
                if let Some(app) = weak.upgrade() {
                    // The timer is spent; forget it before retrying.
                    app.saver().retry_timer.take();
                    app.saver().retry(&app);
                }
            }),
        );
        self.retry_timer.set(Some(timer));
    }
}

/// Writes the settings file in the background: one write at a time, only
/// the newest settings once it finishes; the process is kept alive
/// meanwhile. Failures are reported to the application; the settings then
/// stay in effect for this run only.
#[derive(Default)]
pub(crate) struct SettingsSaver {
    in_flight: Cell<bool>,
    pending: RefCell<Option<(PathBuf, Settings)>>,
    keep_alive: RefCell<Option<KeepAlive>>,
}

impl SettingsSaver {
    /// Schedules `settings` to be written to `path`.
    pub(crate) fn submit(&self, app: &App, path: PathBuf, settings: Settings) {
        if self.in_flight.replace(true) {
            self.pending.replace(Some((path, settings)));
            return;
        }
        if self.keep_alive.borrow().is_none() {
            let keep_alive = app.host().keep_alive();
            self.keep_alive.replace(Some(keep_alive));
        }
        spawn_settings_save(app, (path, settings));
    }

    fn finished(&self, app: &App, result: Result<(), String>) {
        let next = self.pending.take();
        match next {
            Some(job) => spawn_settings_save(app, job),
            None => {
                self.in_flight.set(false);
                self.keep_alive.take();
            }
        }
        if let Err(e) = result {
            log::error!("Failed to save settings: {e}");
            app.notify_notice(Notice::SettingsNotSaved);
        }
    }
}

fn spawn_settings_save(app: &App, (path, settings): (PathBuf, Settings)) {
    let saving = worker::run("kontofux-settings", move || kontofux_core::save_settings(&path, &settings));
    let app = app.clone();
    let host = app.host_rc();
    host.spawn(Box::pin(async move {
        let result = saving
            .await
            .map_err(|_| "the settings worker thread failed".to_string())
            .and_then(|saved| saved.map_err(|e| e.to_string()));
        app.settings_saver().finished(&app, result);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Times as milliseconds after an arbitrary start.
    fn at(ms: u64) -> Instant {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *START.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    const DELAY: u64 = SAVE_DELAY.as_millis() as u64;
    const MAX: u64 = MAX_SAVE_DELAY.as_millis() as u64;

    /// The saver after one change at 0 whose save runs (generation 1).
    fn saving() -> SaverState<&'static str> {
        let mut state = SaverState::default();
        state.change(at(0));
        assert_eq!(state.tick(at(DELAY)), Next::Save(1));
        state
    }

    #[test]
    fn a_change_is_saved_once_no_further_change_came_for_the_delay() {
        let mut state = SaverState::<()>::default();

        assert_eq!(state.change(at(0)), Next::WakeAt(at(DELAY)));
        assert!(state.is_busy(), "a save is due");
        assert!(!state.has_unsaved_changes(), "nothing failed");
        assert_eq!(state.tick(at(DELAY - 1)), Next::WakeAt(at(DELAY)), "woken early");
        assert_eq!(state.tick(at(DELAY)), Next::Save(1));
        assert_eq!(state.tick(at(DELAY + 1)), Next::Nothing, "already running");

        assert_eq!(state.finish(true, at(DELAY + 50)).next, Next::Nothing);
        assert!(!state.is_busy());
        assert!(!state.has_unsaved_changes());
    }

    /// Everything is saved only with no change in memory, due or being
    /// written: a backup may link the file then instead of writing a copy.
    #[test]
    fn all_is_saved_only_once_the_newest_change_is_on_disk() {
        let mut state = SaverState::<()>::default();
        assert!(state.all_saved(), "a new session");
        state.change(at(0));
        assert!(!state.all_saved(), "due");
        assert_eq!(state.tick(at(DELAY)), Next::Save(1));
        assert!(!state.all_saved(), "being written");
        state.finish(false, at(DELAY + 10));
        assert!(!state.all_saved(), "failed");
        assert_eq!(state.retry(at(DELAY + 20)), Next::Save(1));
        state.finish(true, at(DELAY + 30));
        assert!(state.all_saved());
    }

    /// Changes at `times` (ms) and then the timer, as the app drives it;
    /// which generation is saved when.
    fn saves_of(times: &[u64]) -> Vec<(u64, u64)> {
        let mut state = SaverState::<()>::default();
        let mut wake = None;
        let mut saves = Vec::new();
        let follow = |next, now, saves: &mut Vec<_>, wake: &mut Option<u64>| match next {
            Next::Save(generation) => saves.push((now, generation)),
            Next::WakeAt(instant) => *wake = Some(instant.duration_since(at(0)).as_millis() as u64),
            Next::Nothing => {}
        };
        let mut events: Vec<u64> = times.to_vec();
        events.push(u64::MAX);
        for change in events {
            while let Some(time) = wake.filter(|&time| time <= change) {
                wake = None;
                let next = state.tick(at(time));
                follow(next, time, &mut saves, &mut wake);
                if let Next::Save(_) = next {
                    // Saving takes 10 ms.
                    let finished = state.finish(true, at(time + 10));
                    follow(finished.next, time + 10, &mut saves, &mut wake);
                }
            }
            if change != u64::MAX {
                let next = state.change(at(change));
                follow(next, change, &mut saves, &mut wake);
            }
        }
        saves
    }

    #[test]
    fn bursts_of_changes_are_saved_together_and_never_wait_longer_than_the_maximum() {
        /// Changes at these times (ms); the saves: when, which generation.
        type Case = (&'static [u64], &'static [(u64, u64)]);
        let cases: [Case; 4] = [
            // One change: saved after the delay.
            (&[0], &[(DELAY, 1)]),
            // Changes within the delay of each other: one save, after the last.
            (&[0, 300, 600], &[(600 + DELAY, 3)]),
            // A pause longer than the delay: two saves.
            (&[0, DELAY + 100], &[(DELAY, 1), (2 * DELAY + 100, 2)]),
            // A continuous burst: saved at the maximum delay (with the
            // changes up to then), then again.
            (&[0, 500, 1000, 1500, 2000, 2500, 3000, 3500], &[(MAX, 6), (3500 + DELAY, 8)]),
        ];
        for (changes, expected) in cases {
            assert_eq!(saves_of(changes), expected, "changes at {changes:?}");
        }
    }

    #[test]
    fn hurrying_starts_a_due_save_and_its_follow_ups_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));

        assert_eq!(state.hurry(at(10)), Next::Save(1));
        assert_eq!(state.change(at(20)), Next::Nothing, "the running save comes first");
        assert_eq!(state.finish(true, at(30)).next, Next::Save(2), "no waiting until everything is on disk");
        assert_eq!(state.finish(true, at(40)).next, Next::Nothing);

        assert_eq!(state.change(at(50)), Next::WakeAt(at(50 + DELAY)), "then changes wait again");
    }

    #[test]
    fn hurrying_with_everything_saved_or_a_failed_save_does_nothing() {
        let mut state = SaverState::<()>::default();
        assert_eq!(state.hurry(at(0)), Next::Nothing);

        let mut state = saving();
        state.finish(false, at(DELAY + 10));
        assert!(state.has_unsaved_changes());

        assert_eq!(state.hurry(at(DELAY + 20)), Next::Nothing, "that is for the retry");
    }

    #[test]
    fn changes_during_a_save_are_coalesced_into_one_follow_up_save_of_the_newest() {
        let mut state = saving();

        state.change(at(DELAY + 1));
        state.change(at(DELAY + 2));

        let first = state.finish(true, at(DELAY + 10));
        assert_eq!(first.next, Next::WakeAt(at(2 * DELAY + 2)));
        assert_eq!(state.tick(at(2 * DELAY + 2)), Next::Save(3), "the newest change is saved next");
        assert_eq!(state.finish(true, at(2 * DELAY + 20)).next, Next::Nothing);
        assert!(!state.is_busy());
        assert!(!state.has_unsaved_changes());
    }

    #[test]
    fn a_failed_save_leaves_unsaved_changes_until_a_retry_succeeds() {
        let mut state = saving();

        let failed = state.finish(false, at(DELAY + 10));
        assert_eq!(failed.next, Next::Nothing, "not again at once");
        assert!(state.last_failed());
        assert!(state.has_unsaved_changes());

        assert_eq!(state.retry(at(DELAY + 20)), Next::Save(1));
        assert_eq!(state.retry(at(DELAY + 30)), Next::Nothing, "already running");
        assert_eq!(state.finish(true, at(DELAY + 40)).next, Next::Nothing);
        assert!(!state.last_failed());
        assert!(!state.has_unsaved_changes());
        assert_eq!(state.retry(at(DELAY + 50)), Next::Nothing, "nothing left to save");
    }

    #[test]
    fn a_retry_also_starts_a_due_save_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));

        assert_eq!(state.retry(at(1)), Next::Save(1));
    }

    #[test]
    fn a_failed_hurried_save_is_not_repeated_at_once() {
        let mut state = SaverState::<()>::default();
        state.change(at(0));
        state.hurry(at(1));

        assert_eq!(state.finish(false, at(2)).next, Next::Nothing);
        assert_eq!(state.change(at(3)), Next::WakeAt(at(3 + DELAY)), "the next change waits again");
    }

    #[test]
    fn save_1_fails_while_2_is_pending_and_2_succeeds() {
        let mut state = saving();
        state.change(at(DELAY + 1));
        assert_eq!(state.flush("waits for 2", at(DELAY + 2)), Flushed::Later(Next::Nothing));

        let failed = state.finish(false, at(DELAY + 10));
        assert!(failed.settled.is_empty(), "the waiter needs change 2");
        assert_eq!(failed.next, Next::Save(2), "a waiter doesn't wait for the delay");
        let saved = state.finish(true, at(DELAY + 20));

        assert_eq!(saved.settled, ["waits for 2"]);
        assert!(!state.has_unsaved_changes(), "save 2 contains change 1");
        assert!(!state.last_failed());
    }

    #[test]
    fn flushing_a_due_change_saves_it_at_once() {
        let mut state = SaverState::default();
        state.change(at(0));

        assert_eq!(state.flush("waiter", at(1)), Flushed::Later(Next::Save(1)));
        assert!(state.is_busy());
        let saved = state.finish(true, at(2));

        assert_eq!(saved.settled, ["waiter"]);
        assert_eq!(saved.next, Next::Nothing);
    }

    #[test]
    fn a_flush_during_a_coalesced_save_waits_for_the_follow_up() {
        let mut state = saving();
        assert_eq!(state.flush("old", at(DELAY + 1)), Flushed::Later(Next::Nothing));
        state.change(at(DELAY + 2));
        assert_eq!(state.flush("new", at(DELAY + 3)), Flushed::Later(Next::Nothing));

        let first = state.finish(true, at(DELAY + 10));
        assert_eq!(first.settled, ["old"]);
        assert_eq!(first.next, Next::Save(2));
        let second = state.finish(true, at(DELAY + 20));
        assert_eq!(second.settled, ["new"]);
    }

    #[test]
    fn a_failed_save_settles_its_waiters_as_not_saved() {
        let mut state = SaverState::default();
        state.change(at(0));
        assert_eq!(state.flush("waiter", at(1)), Flushed::Later(Next::Save(1)));

        let failed = state.finish(false, at(2));

        assert_eq!(failed.settled, ["waiter"]);
        assert_eq!(state.flush("later", at(3)), Flushed::Now("later", false), "idle with unsaved changes");
    }

    #[test]
    fn flushing_an_idle_saver_answers_at_once() {
        let mut state = SaverState::default();
        assert_eq!(state.flush(1, at(0)), Flushed::Now(1, true));
        state.change(at(1));
        state.retry(at(2));
        state.finish(true, at(3));
        assert_eq!(state.flush(2, at(4)), Flushed::Now(2, true));
    }

    #[test]
    fn a_new_session_starts_without_unsaved_changes() {
        let mut state = saving();
        state.finish(false, at(DELAY + 10));
        assert!(state.has_unsaved_changes());

        state.begin_session();

        assert!(!state.has_unsaved_changes());
        assert!(!state.last_failed());
        assert_eq!(state.change(at(DELAY + 20)), Next::WakeAt(at(2 * DELAY + 20)));
        assert_eq!(state.retry(at(DELAY + 30)), Next::Save(2), "generations keep counting");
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
        assert_eq!(SaveFailure::ChangedOnDisk.remedy(), SaveRemedy::KeepMyVersion, "retrying can't help");
        assert_eq!(SaveFailure::DiskFull.remedy(), SaveRemedy::TryAgain);
        let messages = [
            SaveFailure::ChangedOnDisk,
            SaveFailure::DiskFull,
            SaveFailure::PermissionDenied,
            SaveFailure::ReadOnly,
            SaveFailure::Other,
        ]
        .map(|failure| failure.message().body);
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
