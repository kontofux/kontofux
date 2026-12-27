/* application.rs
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

// The application without a toolkit: one `App` per process owns the
// settings, the session, the savers, undo, the report analysis, locking and
// the end of the desktop session. A shell creates it with its `Host`,
// registers an observer and calls its commands; see docs/architecture.md,
// "Application layer". Locking is in `lock`, unlocking, creating and the
// password change in `password`.

mod backups;
mod lock;
mod password;

use std::cell::{Cell, Ref, RefCell};
use std::future::Future;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use kontofux_core::reports::Analysis;
use kontofux_core::{Database, Date, FlickerSettings, Settings};

pub(crate) use self::backups::is_disk_full;
use self::backups::BackupJobs;
pub use self::backups::CheckedBackup;
use self::lock::LockRequest;
pub use self::lock::{OrderHold, UnlockHold};
pub use self::password::Unlocked;
use crate::analysis::AnalysisService;
use crate::auto_lock::IdleMonitor;
use crate::change::{Change, Changed, Touched};
use crate::data_guard::UnfinishedVersion;
use crate::host::{Host, SessionEndInhibitor};
use crate::i18n::gettext;
use crate::lifecycle::{LockTrigger, SessionInhibition, SessionWait};
use crate::message::UserMessage;
use crate::paths::AppDirs;
use crate::saver::{SaveFailure, Saver, SettingsSaver, Snapshot};
use crate::session::Session;
use crate::undo::{UndoOutcome, UndoState, UndoToken};

/// The application; a cheap handle to the one instance, which lives on the
/// UI thread (see the module documentation).
#[derive(Clone)]
pub struct App(Rc<Inner>);

/// A handle that doesn't keep the application alive (for timers and
/// guards).
#[derive(Clone)]
pub(crate) struct WeakApp(Weak<Inner>);

impl WeakApp {
    pub(crate) fn upgrade(&self) -> Option<App> {
        self.0.upgrade().map(App)
    }
}

struct Inner {
    host: Rc<dyn Host>,
    dirs: AppDirs,
    /// The current user preferences: always there, independent of whether
    /// a database is unlocked (settings need no password).
    settings: Cell<Settings>,
    /// Whether changed settings may be written. `false` when the settings
    /// file exists but could not be read at startup: writing would replace
    /// preferences that may well still be intact.
    settings_writable: bool,
    /// The single unlocked-database session (there is at most one,
    /// whatever the number of windows). Ends when the database locks.
    session: RefCell<Option<Session>>,
    saver: Saver,
    settings_saver: SettingsSaver,
    analysis: AnalysisService,
    /// The most recent undoable change, while its toast shows; the
    /// database as it was before it.
    undo: RefCell<UndoState<Arc<Database>>>,
    idle: IdleMonitor,
    lock: LockRequest,
    /// Makes the desktop session's end wait for an order being sent or a
    /// save (see [`App::session_ending`]).
    session_inhibition: RefCell<SessionInhibition<SessionEndInhibitor>>,
    /// The time of a start over that failed part way, so that trying again
    /// moves the rest into the same folder (see [`App::plan_start_over`]).
    failed_start_over: Cell<Option<std::time::SystemTime>>,
    /// Whether this build may open a database at all (see `data_guard`).
    data_access: Cell<Result<(), UnfinishedVersion>>,
    /// Backups being written (see `backups`).
    backup_jobs: BackupJobs,
    observers: Observers,
}

/// The settings to start with, read before the application exists (the
/// language must be known before translations are set up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartSettings {
    pub settings: Settings,
    /// Whether changes may be written (see [`StartSettings::load`]).
    pub writable: bool,
}

impl StartSettings {
    /// The preferences in the file at `path`, and whether changes may be
    /// written. An unreadable file is moved aside (`settings.xml.broken`)
    /// before defaults are used, so that saving them later destroys
    /// nothing; a file that could not be read at all (a possibly passing
    /// I/O error) is never overwritten in this run. Reads the file on the
    /// calling thread: for the start, before any window shows.
    pub fn load(path: &Path) -> Self {
        use kontofux_core::SettingsError;

        let defaults = Settings::default();
        match kontofux_core::load_or_create_settings(path) {
            Ok(settings) => StartSettings { settings, writable: true },
            Err(e @ (SettingsError::Parse(_) | SettingsError::TooLarge)) => {
                match kontofux_core::set_aside_broken_settings(path) {
                    Ok(broken) => {
                        log::warn!("Settings unreadable ({e}), kept as {} and using defaults", broken.display());
                        StartSettings { settings: defaults, writable: true }
                    }
                    Err(set_aside) => {
                        log::warn!("Settings unreadable ({e}) and could not be kept ({set_aside}); using defaults");
                        StartSettings { settings: defaults, writable: false }
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to read settings ({e}); using defaults and not saving changes this run");
                StartSettings { settings: defaults, writable: false }
            }
        }
    }
}

/// What the application tells its shell; see [`App::add_observer`]. Every
/// method is called on the UI thread, with no borrow of the application
/// held: it may call back into it and read the database. Changing the
/// database from [`Self::database_changed`] or [`Self::locked`] is not
/// supported: undo and the order of the notifications assume that a change
/// is announced only after the one before it, and while the database locks
/// a change is refused (it could not be saved any more).
pub trait AppObserver {
    /// A database was unlocked or created: show it, and tell the user what
    /// `unlocked` says the session found left from the last run (in one
    /// place, not in every window). The first thing observers hear of a
    /// session.
    fn session_started(&self, unlocked: Unlocked) {
        let _ = unlocked;
    }

    /// The database changed; `change` says which views it touched.
    fn database_changed(&self, change: Changed) {
        let _ = change;
    }

    /// A new report analysis is there ([`App::analysis`]); `touched` are
    /// the transactions whose categories, transfers or recurring payments
    /// may differ from the previous one.
    fn analysis_published(&self, touched: Touched) {
        let _ = touched;
    }

    /// A save attempt ended.
    fn save_finished(&self, save: SaveFinished) {
        let _ = save;
    }

    /// The preferences changed: what shows a number or a colour shows it
    /// anew (a changed language applies from the next start).
    fn settings_changed(&self, settings: Settings) {
        let _ = settings;
    }

    /// An automatic lock was refused because the latest changes are not
    /// saved; say so until the user is back (once per absence).
    fn lock_refused(&self) {}

    /// The database is locking: forget everything shown of it, close what
    /// shows it, show the password page. The session's data is dropped
    /// right after this returns.
    fn locked(&self, trigger: LockTrigger) {
        let _ = trigger;
    }

    /// Something to tell the user ([`Notice::message`]).
    fn notice(&self, notice: Notice) {
        let _ = notice;
    }
}

/// Names a registered observer, for [`App::remove_observer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObserverToken(u64);

/// The end of a save attempt, as [`AppObserver::save_finished`] hears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveFinished {
    pub succeeded: bool,
    /// Why the newest save failed, if it did (a banner names the cause
    /// until a save succeeds).
    pub failure: Option<SaveFailure>,
    /// No save runs or is due any more: what waited for the saves (a
    /// window closing) may go on.
    pub saver_idle: bool,
}

/// A message for the user that no command returns (see
/// [`AppObserver::notice`]); the kind tells the shell where it belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// The user asked to lock during bank activity: it locks afterwards.
    LocksAfterBankActivity,
    /// The user asked to lock, but the latest changes are not saved.
    CantLockWhileUnsaved,
    /// The preferences could not be saved (shown where the user changes
    /// them, if that is open).
    SettingsNotSaved,
    /// A backup was not made: the disk is almost full (once per session).
    BackupSkipped,
}

impl Notice {
    pub fn message(self) -> UserMessage {
        UserMessage::text(match self {
            Notice::LocksAfterBankActivity => gettext("Kontofux locks once the bank operation has finished"),
            Notice::CantLockWhileUnsaved => gettext("Kontofux can't lock while your latest changes are not saved"),
            Notice::SettingsNotSaved => gettext("Preferences could not be saved and apply only until Kontofux quits"),
            Notice::BackupSkipped => crate::backups::no_space_text(),
        })
    }
}

/// Why the end of the desktop session has to wait, as the desktop shows it.
fn session_wait_reason(wait: SessionWait) -> String {
    match wait {
        // Translators: why logging out or shutting down has to
        // wait, as the desktop shows it next to the app's name.
        SessionWait::Order => gettext("An order is being sent to your bank"),
        // Translators: why logging out or shutting down has to
        // wait, as the desktop shows it next to the app's name.
        SessionWait::Save => gettext("Saving your latest changes"),
    }
}

/// The registered observers, held weakly.
#[derive(Default)]
struct Observers {
    registered: RefCell<Vec<(ObserverToken, Weak<dyn AppObserver>)>>,
    last_token: Cell<u64>,
}

impl Observers {
    fn add(&self, observer: &Rc<dyn AppObserver>) -> ObserverToken {
        let token = ObserverToken(self.last_token.get() + 1);
        self.last_token.set(token.0);
        self.registered.borrow_mut().push((token, Rc::downgrade(observer)));
        token
    }

    fn remove(&self, token: ObserverToken) {
        self.registered.borrow_mut().retain(|(registered, _)| *registered != token);
    }

    fn is_registered(&self, token: ObserverToken) -> bool {
        self.registered.borrow().iter().any(|(registered, _)| *registered == token)
    }

    /// Calls `tell` with every observer, with no borrow held; one removed
    /// meanwhile is skipped, one added meanwhile waits for the next time.
    fn tell(&self, tell: impl Fn(&dyn AppObserver)) {
        let observers: Vec<(ObserverToken, Rc<dyn AppObserver>)> = {
            let mut registered = self.registered.borrow_mut();
            registered.retain(|(_, observer)| observer.strong_count() > 0);
            registered.iter().filter_map(|(token, observer)| Some((*token, observer.upgrade()?))).collect()
        };
        for (token, observer) in observers {
            if self.is_registered(token) {
                tell(&*observer);
            }
        }
    }
}

impl App {
    /// The application, with the settings read at the start; `dirs` says
    /// where its files are.
    pub fn new(host: Rc<dyn Host>, dirs: AppDirs, settings: StartSettings) -> App {
        let now = host.now();
        crate::dates::set_chosen_style(settings.settings.date_style);
        App(Rc::new(Inner {
            host,
            dirs,
            settings: Cell::new(settings.settings),
            settings_writable: settings.writable,
            session: RefCell::default(),
            saver: Saver::default(),
            settings_saver: SettingsSaver::default(),
            analysis: AnalysisService::default(),
            undo: RefCell::default(),
            idle: IdleMonitor::new(now),
            lock: LockRequest::default(),
            session_inhibition: RefCell::default(),
            failed_start_over: Cell::new(None),
            data_access: Cell::new(crate::data_guard::check()),
            backup_jobs: BackupJobs::default(),
            observers: Observers::default(),
        }))
    }

    /// Asked before anything touches a database file (see `data_guard`).
    fn may_open_data(&self) -> Result<(), UnfinishedVersion> {
        self.0.data_access.get()
    }

    /// Behaves from now on like a build that may not open the user's data:
    /// tests always run in dev mode, where every build opens its data.
    #[cfg(any(test, feature = "test-support"))]
    pub fn refuse_data_for_tests(&self) {
        self.0.data_access.set(Err(UnfinishedVersion));
    }

    /// Tells `observer` what happens from now on, until it is removed or
    /// dropped: the application keeps only a weak reference, so the caller
    /// keeps it alive (and it must hold the application weakly).
    pub fn add_observer(&self, observer: &Rc<dyn AppObserver>) -> ObserverToken {
        self.0.observers.add(observer)
    }

    /// Tells the observer of `token` nothing more, also if a notification
    /// is under way.
    pub fn remove_observer(&self, token: ObserverToken) {
        self.0.observers.remove(token);
    }

    /// Where the application's files are. For Rust callers; the owned form
    /// is a clone (`AppDirs` is `Clone`).
    pub fn dirs(&self) -> &AppDirs {
        &self.0.dirs
    }

    /// The current user preferences.
    pub fn settings(&self) -> Settings {
        self.0.settings.get()
    }

    /// Makes `settings` the current preferences and saves them in the
    /// background (Preferences calls this on every change); observers show
    /// them. A changed language is only stored: it applies from the next
    /// start.
    pub fn update_settings(&self, settings: Settings) {
        if self.settings() == settings {
            return;
        }
        let backups_changed = self.settings().backups != settings.backups;
        self.0.settings.set(settings);
        crate::dates::set_chosen_style(settings.date_style);
        self.persist_settings(settings);
        if backups_changed {
            self.apply_backup_policy();
        }
        self.0.observers.tell(|observer| observer.settings_changed(settings));
    }

    /// Stores the size and speed of the chipTAN flicker code the user chose
    /// in a TAN dialog, if they changed (saved in the background like every
    /// other setting; nothing else needs showing anew).
    pub fn set_flicker_settings(&self, flicker: FlickerSettings) {
        let current = self.settings();
        if current.flicker == flicker {
            return;
        }
        let settings = Settings { flicker, ..current };
        self.0.settings.set(settings);
        self.persist_settings(settings);
    }

    /// Saves `settings` in the background, unless the file must not be
    /// written this run (see [`StartSettings::writable`]).
    fn persist_settings(&self, settings: Settings) {
        if self.0.settings_writable {
            self.0.settings_saver.submit(self, self.0.dirs.settings_path(), settings);
        } else {
            log::warn!("Not saving the settings: the settings file could not be read at startup");
        }
    }

    /// The unlocked-database session, if the database is unlocked. For
    /// Rust callers; the borrow must end before anything changes the
    /// session (a `mutate` during it would panic). [`Self::database`] is
    /// the owned form.
    pub fn session(&self) -> Ref<'_, Option<Session>> {
        self.0.session.borrow()
    }

    /// The session's database as it is now; `None` while locked.
    pub fn database(&self) -> Option<Arc<Database>> {
        self.session().as_ref().map(|session| Arc::clone(&session.database))
    }

    /// What `read` reads from the session's database; `None` while the
    /// database is locked. The session stays borrowed only while `read`
    /// runs, so nothing done with its result can meet the borrow.
    pub fn with_database<R>(&self, read: impl FnOnce(&Database) -> R) -> Option<R> {
        self.session().as_ref().map(|session| read(&session.database))
    }

    /// The one way to change the session database: applies `f`, saves the
    /// result in the background and tells the observers what `change`
    /// touched. `None` (and `f` is not called) if the database is locked,
    /// or locking (from [`AppObserver::locked`]). `f` must not touch the
    /// application.
    ///
    /// A `change` that names the transactions it touched ([`Change::on`])
    /// must name every one `f` may add, edit or remove. For Rust callers
    /// while their modules move to named commands (docs/architecture.md,
    /// "Application layer").
    pub fn mutate<R>(&self, change: impl Into<Changed>, f: impl FnOnce(&mut Database) -> R) -> Option<R> {
        let result = self.apply(f)?;
        self.database_changed(change.into());
        Some(result)
    }

    /// [`Self::mutate`] for a change that may be refused: saves and tells
    /// the observers only if `f` succeeded; if it fails, the database stays
    /// as it was before `f`, whatever `f` changed.
    pub fn try_mutate<T, E>(
        &self,
        change: impl Into<Changed>,
        f: impl FnOnce(&mut Database) -> Result<T, E>,
    ) -> Option<Result<T, E>> {
        self.change_database(change.into(), f)
    }

    /// [`Self::try_mutate`] for a change the user may undo right afterwards
    /// (see [`Self::undo`]); only the newest such change can be undone.
    pub fn mutate_with_undo<T, E>(
        &self,
        change: impl Into<Changed>,
        f: impl FnOnce(&mut Database) -> Result<T, E>,
    ) -> Option<Result<(T, UndoToken), E>> {
        // Shares everything with the session's version, and keeps it from
        // being changed in place: the change copies the database first
        // (cheaply, see `kontofux_core::Transactions`).
        let before = self.database()?;
        let result = self.change_database(change.into(), f)?;
        Some(result.map(|value| (value, self.0.undo.borrow_mut().record(self.0.saver.generation(), before))))
    }

    /// Puts the database back to how it was before the change `token`
    /// names, if nothing changed since (and saves that).
    pub fn undo(&self, token: UndoToken) -> UndoOutcome {
        let before = self.0.undo.borrow_mut().undo(token, self.0.saver.generation());
        let before = match before {
            Ok(before) => before,
            Err(outcome) => return outcome,
        };
        let restored = match self.0.session.borrow_mut().as_mut() {
            Some(session) => {
                session.database = before;
                true
            }
            None => false,
        };
        if !restored {
            return UndoOutcome::Gone;
        }
        self.database_changed(Change::Ledger.into());
        UndoOutcome::Restored
    }

    /// Drops the undo point of `token` (its toast went away, or the caller
    /// offers none), freeing the version of the database it keeps.
    pub fn forget_undo(&self, token: UndoToken) {
        self.0.undo.borrow_mut().forget(token);
    }

    /// Applies a change that may fail; the one place for it. A refused
    /// change leaves the database as it was, also if `f` changed it before
    /// failing: the version from before is put back, unannounced.
    fn change_database<T, E>(
        &self,
        change: Changed,
        f: impl FnOnce(&mut Database) -> Result<T, E>,
    ) -> Option<Result<T, E>> {
        // Shared with the session's version: `f` changes a copy.
        let before = self.database()?;
        let result = self.apply(f)?;
        match &result {
            Ok(_) => self.database_changed(change),
            Err(_) => {
                if let Some(session) = self.0.session.borrow_mut().as_mut() {
                    session.database = before;
                }
            }
        }
        Some(result)
    }

    fn apply<R>(&self, f: impl FnOnce(&mut Database) -> R) -> Option<R> {
        if self.is_locking() {
            log::warn!("Refused a change of the database while it locks: it could not be saved");
            return None;
        }
        let mut session = self.0.session.borrow_mut();
        let session = session.as_mut()?;
        Some(f(Arc::make_mut(&mut session.database)))
    }

    /// The order is fixed: the saver, undo, the analysis, then observers.
    fn database_changed(&self, change: Changed) {
        self.record_change(&change);
        self.0.observers.tell(|observer| observer.database_changed(change.clone()));
    }

    /// Tells the saver, undo and (if reports show `change`) the analysis
    /// that the database changed; in this order.
    fn record_change(&self, change: &Changed) {
        self.0.saver.changed(self);
        // An older undo point can't be restored any more.
        self.0.undo.borrow_mut().changed(self.0.saver.generation());
        if change.kind.views().reports {
            self.0.analysis.request(self);
        }
    }

    /// Saves everything changed so far now; the result says once it is on
    /// disk, `false` if the save failed (the changes then exist only in
    /// memory). For whatever relies on the file being current.
    pub fn flush(&self) -> impl Future<Output = bool> + 'static {
        self.0.saver.flush(self)
    }

    /// Saves the pending changes now instead of after the usual delay, and
    /// what changes until everything is on disk (a window closes, a bank
    /// operation's results came in).
    pub fn hurry_save(&self) {
        self.0.saver.hurry(self);
    }

    /// Saves again now after a failure (the user asked).
    pub fn retry_save(&self) {
        self.0.saver.retry(self);
    }

    /// Whether a save runs or is due.
    pub fn save_busy(&self) -> bool {
        self.0.saver.is_busy()
    }

    /// Whether the newest changes failed to save and no save runs or is
    /// due.
    pub fn has_unsaved_changes(&self) -> bool {
        self.0.saver.has_unsaved_changes()
    }

    /// Why the most recent save failed, if it did.
    pub fn save_failure(&self) -> Option<SaveFailure> {
        self.0.saver.failure()
    }

    /// The process ends: writes a save that runs or is due on this thread
    /// (blocking; it may not have much time, the desktop session may be
    /// ending) and stops the inactivity check. Changes that could not be
    /// saved are left alone: the user was told and may have chosen to drop
    /// them.
    pub fn shutdown(&self) {
        if self.0.saver.is_busy() {
            self.0.saver.save_at_exit(self);
        }
        self.0.idle.stop(self);
    }

    /// The newest report analysis, if one was built for this session yet.
    pub fn analysis(&self) -> Option<Arc<Analysis>> {
        self.0.analysis.current()
    }

    /// Rebuilds the analysis if it was made for another day than `today`
    /// (the app stayed open past midnight).
    pub fn refresh_analysis_if_outdated(&self, today: Date) {
        self.0.analysis.refresh_if_outdated(self, today);
    }

    pub(crate) fn host(&self) -> &dyn Host {
        &*self.0.host
    }

    /// The host, to move into what outlives a borrow of the application.
    pub(crate) fn host_rc(&self) -> Rc<dyn Host> {
        Rc::clone(&self.0.host)
    }

    pub(crate) fn downgrade(&self) -> WeakApp {
        WeakApp(Rc::downgrade(&self.0))
    }

    pub(crate) fn saver(&self) -> &Saver {
        &self.0.saver
    }

    pub(crate) fn settings_saver(&self) -> &SettingsSaver {
        &self.0.settings_saver
    }

    pub(crate) fn analysis_service(&self) -> &AnalysisService {
        &self.0.analysis
    }

    pub(crate) fn idle_monitor(&self) -> &IdleMonitor {
        &self.0.idle
    }

    /// What a save writes now: the current version (an `Arc` clone).
    pub(crate) fn save_snapshot(&self) -> Option<Snapshot> {
        self.session().as_ref().map(|session| Snapshot {
            file: Arc::clone(&session.file),
            key: Arc::clone(&session.key),
            database: Arc::clone(&session.database),
        })
    }

    /// Called by the saver after every completed save attempt: observers
    /// show or clear the failure and complete what waited for the saves;
    /// then the end of the desktop session and a lock that waited for the
    /// save go on.
    pub(crate) fn save_finished(&self, succeeded: bool) {
        let save = SaveFinished { succeeded, failure: self.0.saver.failure(), saver_idle: !self.0.saver.is_busy() };
        self.0.observers.tell(|observer| observer.save_finished(save));
        self.session_event(crate::lifecycle::SessionEvent::SaveEnded);
        if save.saver_idle {
            self.schedule_lock_attempt();
        }
    }

    /// Called by the analysis service when a new analysis is published.
    pub(crate) fn analysis_published(&self, touched: Touched) {
        self.0.observers.tell(|observer| observer.analysis_published(touched.clone()));
    }

    pub(crate) fn notify_notice(&self, notice: Notice) {
        self.0.observers.tell(|observer| observer.notice(notice));
    }
}
