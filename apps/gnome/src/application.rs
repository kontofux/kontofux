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

use std::cell::{Cell, Ref, RefCell};
use std::num::NonZeroU32;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::Database;

use crate::analysis::AnalysisService;
use crate::auto_lock::{IdleMonitor, SleepWatch};
use crate::bank_service::BankService;
use crate::config::{APP_ID, RESOURCE_BASE_PATH};
use crate::paths::settings_path;
use crate::saver::{Saver, SettingsSaver, Snapshot};
use crate::settings_dialog::KontofuxSettingsDialog;
use crate::KontofuxWindow;
use kontofux_app::change::{Change, Changed, Touched};
use kontofux_app::lifecycle::{
    lock_decision, session_end_decision, InhibitorStep, LockDecision, LockState, SessionEndAction, SessionEvent,
    SessionInhibition, SessionWait,
};
use kontofux_app::session::Session;
use kontofux_app::undo::UndoState;
pub(crate) use kontofux_app::undo::{UndoOutcome, UndoToken};
use kontofux_app::VERSION;

/// What asked for the database to lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockTrigger {
    /// The "Lock" action.
    User,
    /// Kontofux went unused for the configured time.
    Inactivity,
    /// The screen locked.
    ScreenLocked,
    /// The computer is about to suspend.
    Suspend,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct KontofuxApplication {
        /// The single unlocked-database session for this running app
        /// instance (there is at most one, regardless of window count).
        /// Ends when the database locks.
        pub(crate) session: RefCell<Option<Session>>,

        /// The current user preferences. Unlike `session`, this is always
        /// populated (loaded once at startup, in `main`) and independent of
        /// whether a database is unlocked, since settings need no password. Every
        /// widget that formats a number reads this cache rather than the
        /// settings file directly; `KontofuxApplication::update_settings`
        /// changes it and saves the file.
        pub(crate) settings: RefCell<kontofux_core::Settings>,

        /// Whether changed settings may be written. `false` when the
        /// settings file exists but could not be read at startup: writing
        /// would replace preferences that may well still be intact.
        pub(crate) settings_writable: Cell<bool>,

        /// Persists the session database; see `crate::saver`.
        pub(crate) saver: Saver,

        /// Persists the settings; see `crate::saver`.
        pub(crate) settings_saver: SettingsSaver,

        /// Runs bank operations in the bank helper; see `crate::bank_service`.
        pub(crate) bank_service: BankService,

        /// Keeps the report analysis up to date; see `crate::analysis`.
        pub(crate) analysis: AnalysisService,

        /// The most recent undoable change, while its toast shows; the
        /// database as it was before it (see `kontofux_app::undo`).
        pub(super) undo: RefCell<UndoState<Arc<Database>>>,

        /// Makes the desktop session's end wait for an order being sent or
        /// a save (see [`super::KontofuxApplication::session_event`]).
        pub(super) session_inhibition: RefCell<SessionInhibition<NonZeroU32>>,
        /// A lock that waits for bank activity or a save to end.
        pub(super) lock_requested: Cell<Option<LockTrigger>>,
        /// The requested lock already saved unsaved changes once more.
        pub(super) lock_save_retried: Cell<bool>,
        /// The notice that an automatic lock was refused shows, and the
        /// user did nothing since.
        pub(super) lock_refusal_shown: Cell<bool>,
        /// Multi-step bank activities under way (see [`UnlockHold`]).
        pub(super) unlock_holds: Cell<usize>,
        /// Short internal operations that must finish before the database
        /// locks (see `KontofuxApplication::hold_unlocked_briefly`).
        pub(super) brief_holds: Cell<usize>,
        /// Locks after the configured inactivity; see `crate::auto_lock`.
        pub(crate) idle: IdleMonitor,
        /// Locks before the computer suspends; see `crate::auto_lock`.
        pub(crate) sleep_watch: RefCell<Option<SleepWatch>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxApplication {
        const NAME: &'static str = "KontofuxApplication";
        type Type = super::KontofuxApplication;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for KontofuxApplication {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.setup_gactions();
            for (action, accelerators) in crate::shortcuts::ACCELERATORS {
                obj.set_accels_for_action(action, accelerators);
            }
            // Lets GTK tell when the screen locks (`screensaver-active`)
            // and when the desktop session is about to end (`query-end`),
            // through the session manager or, in a sandbox, the portal.
            obj.set_register_session(true);
            obj.connect_query_end(|app| app.session_ending());
        }
    }

    impl ApplicationImpl for KontofuxApplication {
        fn startup(&self) {
            self.parent_startup();
            crate::iban_font::load_installed();
            // Copies left by a crash (see `crate::documents`).
            if let Some(dir) = crate::paths::opened_documents_dir() {
                crate::documents::remove_copies(&dir);
            }
            crate::auto_lock::watch_session(&self.obj());
            crate::style::ensure_loaded();
            crate::style::set_palette(self.obj().settings().color_palette);
        }

        fn shutdown(&self) {
            // Closing the windows waits for saves, so one is still running
            // or due only if the desktop session ended without waiting (see
            // `session_ending`); it may not leave much time, so this comes
            // first. Changes that could not be saved are left alone: the
            // user was told and may have chosen to drop them.
            if self.saver.is_busy() {
                self.saver.save_at_exit(&self.obj());
            }
            self.sleep_watch.take();
            self.idle.stop();
            // Decrypted copies of documents the user viewed.
            if let Some(dir) = crate::paths::opened_documents_dir() {
                crate::documents::remove_copies(&dir);
            }
            self.parent_shutdown();
        }

        // We connect to the activate callback to create a window when the application
        // has been launched. Additionally, this callback notifies us when the user
        // tries to launch a "second instance" of the application. When they try
        // to do that, we'll just present any existing window.
        fn activate(&self) {
            let application = self.obj();
            // Get the current window or create one if necessary
            let window = application.active_window().unwrap_or_else(|| {
                let window = KontofuxWindow::new(&*application);
                window.upcast()
            });

            // Ask the window manager/compositor to present the window
            window.present();
        }
    }

    impl GtkApplicationImpl for KontofuxApplication {}
    impl AdwApplicationImpl for KontofuxApplication {}
}

glib::wrapper! {
    pub struct KontofuxApplication(ObjectSubclass<imp::KontofuxApplication>)
        @extends gio::Application, gtk::Application, adw::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

/// Keeps the database from locking while a multi-step bank activity is
/// under way (a synchronization, sending a payment, fetching statements):
/// its results must be stored, and a payment's outcome recorded, before
/// the data goes away. A lock asked for meanwhile happens once the last
/// hold is dropped.
pub(crate) struct UnlockHold {
    app: glib::WeakRef<KontofuxApplication>,
    brief: bool,
}

impl Drop for UnlockHold {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            let holds = if self.brief { &app.imp().brief_holds } else { &app.imp().unlock_holds };
            holds.set(holds.get().saturating_sub(1));
            app.schedule_lock_attempt();
        }
    }
}

/// Makes the end of the desktop session wait while an order is on its way
/// to the bank; from its drop on for the save of what was stored until then
/// (see [`SessionInhibition`]).
pub(crate) struct OrderHold {
    app: glib::WeakRef<KontofuxApplication>,
}

impl Drop for OrderHold {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            // The outcome is saved at once, not after the delay for edits,
            // also if no answer of the helper brought it.
            app.saver().hurry(&app);
            app.session_event(SessionEvent::OrderEnded);
        }
    }
}

impl KontofuxApplication {
    /// `settings` are the preferences as loaded at startup; changes are
    /// written back only if `settings_writable`.
    pub fn new(
        application_id: &str,
        flags: &gio::ApplicationFlags,
        settings: kontofux_core::Settings,
        settings_writable: bool,
    ) -> Self {
        let app: Self = glib::Object::builder()
            .property("application-id", application_id)
            .property("flags", flags)
            .property("resource-base-path", RESOURCE_BASE_PATH)
            .build();
        app.imp().settings.replace(settings);
        app.imp().settings_writable.set(settings_writable);
        app
    }

    /// Saves `settings` in the background, unless the file must not be
    /// written this run (see `settings_writable`).
    fn persist_settings(&self, settings: kontofux_core::Settings) {
        if self.imp().settings_writable.get() {
            self.imp().settings_saver.submit(self, settings_path(), settings);
        } else {
            log::warn!("Not saving the settings: the settings file could not be read at startup");
        }
    }

    /// The current unlocked-database session, if the database is unlocked.
    pub(crate) fn session(&self) -> Ref<'_, Option<Session>> {
        self.imp().session.borrow()
    }

    /// What `read` reads from the session's database; `None` while the
    /// database is locked. The session stays borrowed only while `read`
    /// runs, so nothing done with its result can meet the borrow (a
    /// `mutate` during a borrow of the session would panic).
    pub(crate) fn with_database<R>(&self, read: impl FnOnce(&Database) -> R) -> Option<R> {
        self.session().as_ref().map(|session| read(&session.database))
    }

    /// Records the just-unlocked (or just-created) database as the current
    /// session and shows it in every window.
    pub(crate) fn set_session(&self, session: Session) {
        self.imp().session.replace(Some(session));
        self.imp().saver.begin_session();
        self.imp().analysis.begin_session(self);
        self.imp().idle.start(self);
        for window in self.kontofux_windows() {
            window.show_main_view();
        }
    }

    /// Replaces the session's key (after a password change) and saves
    /// with it. `false` if no database is unlocked.
    pub(crate) fn replace_session_key(&self, key: Arc<kontofux_core::DatabaseKey>) -> bool {
        let replaced = match self.imp().session.borrow_mut().as_mut() {
            Some(session) => {
                session.key = key;
                true
            }
            None => false,
        };
        if replaced {
            self.imp().saver.changed(self);
        }
        replaced
    }

    /// The one way to change the session database: applies `f`, saves the
    /// result in the background and refreshes what `change` touched in
    /// every window. `None` (and `f` is not called) if the database is
    /// locked. `f` must not touch the session itself.
    ///
    /// A `change` that names the transactions it touched
    /// ([`Change::on`]) must name every one `f` may add, edit or remove.
    pub(crate) fn mutate<R>(&self, change: impl Into<Changed>, f: impl FnOnce(&mut Database) -> R) -> Option<R> {
        let result = self.apply(f)?;
        self.database_changed(&change.into());
        Some(result)
    }

    /// [`Self::mutate`] for a change that may be refused: saves and
    /// refreshes only if `f` succeeded (it must leave the database
    /// unchanged when it fails).
    pub(crate) fn try_mutate<T, E>(
        &self,
        change: impl Into<Changed>,
        f: impl FnOnce(&mut Database) -> Result<T, E>,
    ) -> Option<Result<T, E>> {
        let result = self.apply(f)?;
        if result.is_ok() {
            self.database_changed(&change.into());
        }
        Some(result)
    }

    /// [`Self::try_mutate`] for a change the user may undo right afterwards
    /// (see [`Self::undo`]); only the newest such change can be undone.
    pub(crate) fn mutate_with_undo<T, E>(
        &self,
        change: impl Into<Changed>,
        f: impl FnOnce(&mut Database) -> Result<T, E>,
    ) -> Option<Result<(T, UndoToken), E>> {
        // Shares everything with the session's version, and keeps it from
        // being changed in place: the change copies the database first
        // (cheaply, see `kontofux_core::Transactions`).
        let before = self.session().as_ref().map(|session| Arc::clone(&session.database))?;
        let result = self.try_mutate(change, f)?;
        Some(result.map(|value| (value, self.imp().undo.borrow_mut().record(self.saver().generation(), before))))
    }

    /// Puts the database back to how it was before the change `token`
    /// names, if nothing changed since (and saves that).
    pub(crate) fn undo(&self, token: UndoToken) -> UndoOutcome {
        let before = self.imp().undo.borrow_mut().undo(token, self.saver().generation());
        let before = match before {
            Ok(before) => before,
            Err(outcome) => return outcome,
        };
        let restored = match self.imp().session.borrow_mut().as_mut() {
            Some(session) => {
                session.database = before;
                true
            }
            None => false,
        };
        if !restored {
            return UndoOutcome::Gone;
        }
        self.database_changed(&Change::Ledger.into());
        UndoOutcome::Restored
    }

    /// Drops the undo point of `token` (its toast went away, or the caller
    /// offers none), freeing the version of the database it keeps.
    pub(crate) fn forget_undo(&self, token: UndoToken) {
        self.imp().undo.borrow_mut().forget(token);
    }

    fn apply<R>(&self, f: impl FnOnce(&mut Database) -> R) -> Option<R> {
        let mut session = self.imp().session.borrow_mut();
        let session = session.as_mut()?;
        Some(f(Arc::make_mut(&mut session.database)))
    }

    fn database_changed(&self, change: &Changed) {
        self.imp().saver.changed(self);
        // An older undo point can't be restored any more.
        self.imp().undo.borrow_mut().changed(self.saver().generation());
        if change.kind.views().reports {
            self.imp().analysis.request(self);
        }
        for window in self.kontofux_windows() {
            window.database_changed(change);
        }
    }

    /// What a save writes now: the current version (an `Arc` clone).
    pub(crate) fn save_snapshot(&self) -> Option<Snapshot> {
        self.session().as_ref().map(|session| Snapshot {
            file: Arc::clone(&session.file),
            key: Arc::clone(&session.key),
            database: Arc::clone(&session.database),
        })
    }

    fn kontofux_windows(&self) -> Vec<KontofuxWindow> {
        self.windows().into_iter().filter_map(|window| window.downcast::<KontofuxWindow>().ok()).collect()
    }

    /// The application's database saver.
    pub(crate) fn saver(&self) -> &Saver {
        &self.imp().saver
    }

    /// The application's settings saver.
    pub(crate) fn settings_saver(&self) -> &SettingsSaver {
        &self.imp().settings_saver
    }

    /// Called by the saver after every completed save attempt: shows or
    /// clears the failure banner, completes window closes that were
    /// waiting for pending changes to reach the disk, and a lock that
    /// waited for the save.
    pub(crate) fn on_save_finished(&self, succeeded: bool) {
        let idle = !self.imp().saver.is_busy();
        let failure = self.imp().saver.failure();
        for window in self.kontofux_windows() {
            window.set_save_failure(failure);
            if idle {
                window.close_if_waiting_for_save(succeeded);
            }
        }
        self.session_event(SessionEvent::SaveEnded);
        if idle {
            self.schedule_lock_attempt();
        }
    }

    /// The desktop session is about to end (the user logs out or shuts
    /// down), which would quit the application without closing its windows:
    /// saves pending changes now and makes the session wait until that
    /// ended (see [`Self::on_save_finished`]), successful or not.
    fn session_ending(&self) {
        match session_end_decision(self.saver().is_busy(), self.saver().has_unsaved_changes()) {
            SessionEndAction::Allow => {}
            SessionEndAction::Save => self.saver().hurry(self),
            SessionEndAction::SaveAgain => self.saver().retry(self),
        }
        self.session_event(SessionEvent::SessionEnding);
    }

    /// Asks the desktop session to wait before it ends, or lets it, as
    /// `event` asks for. The user can always end it anyway.
    fn session_event(&self, event: SessionEvent) {
        let inhibition = &self.imp().session_inhibition;
        let step = inhibition.borrow_mut().on(event, self.saver().is_busy());
        match step {
            InhibitorStep::Nothing => {}
            InhibitorStep::Ask(wait) => {
                let reason = match wait {
                    // Translators: why logging out or shutting down has to
                    // wait, as the desktop shows it next to the app's name.
                    SessionWait::Order => gettext("An order is being sent to your bank"),
                    // Translators: why logging out or shutting down has to
                    // wait, as the desktop shows it next to the app's name.
                    SessionWait::Save => gettext("Saving your latest changes"),
                };
                let window = self.active_window();
                let cookie = self.inhibit(window.as_ref(), gtk::ApplicationInhibitFlags::LOGOUT, Some(&reason));
                // 0: the desktop offers no way to wait.
                inhibition.borrow_mut().asked(NonZeroU32::new(cookie));
            }
            InhibitorStep::Release(cookie) => self.uninhibit(cookie.get()),
        }
    }

    /// Makes the end of the desktop session wait for an order about to be
    /// sent, until the returned hold is dropped, and then until everything
    /// stored by then is on disk; see [`OrderHold`].
    pub(crate) fn hold_session_for_order(&self) -> OrderHold {
        self.session_event(SessionEvent::OrderBegins);
        OrderHold { app: self.downgrade() }
    }

    /// Called by the settings saver when the settings could not be
    /// written: tells the user where they are looking.
    pub(crate) fn on_settings_save_failed(&self) {
        let message = gettext("Preferences could not be saved and apply only until Kontofux quits");
        for window in self.kontofux_windows() {
            match window.visible_dialog().and_downcast::<KontofuxSettingsDialog>() {
                Some(dialog) => dialog.show_toast(&message),
                None => window.show_toast(&message),
            }
        }
    }

    /// The application's bank service.
    pub(crate) fn bank_service(&self) -> &BankService {
        &self.imp().bank_service
    }

    /// The application's report analysis service.
    pub(crate) fn analysis_service(&self) -> &AnalysisService {
        &self.imp().analysis
    }

    /// The newest report analysis, if one was built for this session yet.
    pub(crate) fn analysis(&self) -> Option<Arc<kontofux_core::reports::Analysis>> {
        self.imp().analysis.current()
    }

    /// Called by the analysis service when a new analysis is ready: every
    /// window shows it. `touched` are the transactions whose categories,
    /// transfers or recurring payments may differ from the previous one.
    pub(crate) fn analysis_published(&self, touched: &Touched) {
        for window in self.kontofux_windows() {
            window.analysis_changed(touched);
        }
    }

    /// Called by the bank service when an operation (and its helper
    /// process) has ended: completes window closes that were waiting for
    /// it, and a lock that waited for it.
    pub(crate) fn on_bank_operation_finished(&self) {
        for window in self.kontofux_windows() {
            window.close_if_waiting_for_bank_operation();
        }
        self.schedule_lock_attempt();
    }

    /// Keeps the database unlocked until the returned hold is dropped; see
    /// [`UnlockHold`].
    pub(crate) fn hold_unlocked(&self) -> UnlockHold {
        let holds = &self.imp().unlock_holds;
        holds.set(holds.get() + 1);
        UnlockHold { app: self.downgrade(), brief: false }
    }

    /// Like [`Self::hold_unlocked`], for a short internal operation whose
    /// result needs the session (a password change deriving its new key):
    /// a lock waits for it without telling the user about bank activity.
    pub(crate) fn hold_unlocked_briefly(&self) -> UnlockHold {
        let holds = &self.imp().brief_holds;
        holds.set(holds.get() + 1);
        UnlockHold { app: self.downgrade(), brief: true }
    }

    /// Notes that the user did something: postpones locking for
    /// inactivity (and drops such a lock that waits for bank activity).
    pub(crate) fn note_activity(&self) {
        self.imp().idle.note_activity();
        self.imp().lock_refusal_shown.set(false);
        if self.imp().lock_requested.get() == Some(LockTrigger::Inactivity) {
            self.imp().lock_requested.set(None);
        }
    }

    /// Locks the database: as soon as no bank activity runs and every
    /// change is on disk (see `kontofux_app::lifecycle`). Locking closes open
    /// dialogs, drops the decrypted data and the key, and shows the
    /// password page.
    pub(crate) fn request_lock(&self, trigger: LockTrigger) {
        if self.session().is_none() {
            return;
        }
        let imp = self.imp();
        if imp.lock_requested.get().is_none() {
            imp.lock_save_retried.set(false);
        }
        // A request the user made outranks an automatic one.
        if imp.lock_requested.get() != Some(LockTrigger::User) {
            imp.lock_requested.set(Some(trigger));
        }
        if trigger == LockTrigger::User && lock_decision(self.lock_state()) == LockDecision::AfterBankActivity {
            self.show_toast(&gettext("Kontofux locks once the bank operation has finished"));
        }
        // Requests come straight from the main loop (an action, a timer, a
        // signal), so locking right away interrupts nothing; before a
        // suspend there may be no time to wait for an idle moment.
        self.try_lock();
    }

    fn lock_state(&self) -> LockState {
        LockState {
            bank_busy: self.bank_service().is_busy() || self.imp().unlock_holds.get() > 0,
            brief_hold: self.imp().brief_holds.get() > 0,
            save_busy: self.saver().is_busy(),
            unsaved_changes: self.saver().has_unsaved_changes(),
            save_retried: self.imp().lock_save_retried.get(),
        }
    }

    /// Tries a requested lock once the main loop is idle: never in the
    /// middle of whatever just finished (a bank operation's caller stores
    /// its results first).
    fn schedule_lock_attempt(&self) {
        if self.imp().lock_requested.get().is_none() {
            return;
        }
        let app = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(app) = app.upgrade() {
                app.try_lock();
            }
        });
    }

    fn try_lock(&self) {
        let Some(trigger) = self.imp().lock_requested.get() else {
            return;
        };
        if self.session().is_none() {
            self.imp().lock_requested.set(None);
            return;
        }
        // Changes waiting for their save are saved now, not after a delay.
        self.saver().hurry(self);
        match lock_decision(self.lock_state()) {
            LockDecision::Now => {
                self.imp().lock_requested.set(None);
                self.lock_now(trigger);
            }
            // Tried again when that ends (see the callers of
            // `schedule_lock_attempt`).
            LockDecision::AfterBankActivity | LockDecision::AfterBriefOperation | LockDecision::AfterSave => {}
            LockDecision::SaveFirst => {
                // Flush instead of waiting for the next automatic retry;
                // the lock is tried again once that save has finished.
                self.imp().lock_save_retried.set(true);
                self.saver().retry(self);
                if !self.saver().is_busy() {
                    self.schedule_lock_attempt();
                }
            }
            LockDecision::NotWhileUnsaved => {
                self.imp().lock_requested.set(None);
                self.imp().lock_save_retried.set(false);
                log::warn!("Not locking ({trigger:?}): the latest changes could not be saved");
                if trigger == LockTrigger::User {
                    self.show_toast(&gettext("Kontofux can't lock while your latest changes are not saved"));
                    return;
                }
                if trigger == LockTrigger::Inactivity {
                    // Tried again after another full period, not at every
                    // check of the inactivity timer.
                    self.imp().idle.note_activity();
                }
                // An automatic lock was refused while the user may have been
                // away: the notice stays until they dismiss it (once, until
                // they are back), next to the banner that names the cause.
                if !self.imp().lock_refusal_shown.replace(true) {
                    for window in self.kontofux_windows() {
                        window.show_lock_refused();
                    }
                }
            }
        }
    }

    fn lock_now(&self, trigger: LockTrigger) {
        self.imp().lock_save_retried.set(false);
        self.imp().undo.borrow_mut().clear();
        self.imp().idle.stop();
        self.imp().saver.cancel_timers();
        // No figure derived from the data outlives the session.
        self.imp().analysis.end_session();
        for window in self.kontofux_windows() {
            window.show_locked();
        }
        // The last reference to the key and the database: dropping them
        // zeroizes the key and releases the file lock.
        let session = self.imp().session.take();
        drop(session);
        // Decrypted copies of documents the user viewed.
        if let Some(dir) = crate::paths::opened_documents_dir() {
            glib::spawn_future_local(async move {
                if gio::spawn_blocking(move || crate::documents::remove_copies(&dir)).await.is_err() {
                    log::warn!("Removing opened documents failed unexpectedly");
                }
            });
        }
        log::info!("Database locked ({trigger:?})");
    }

    /// Shows `message` in every window.
    fn show_toast(&self, message: &str) {
        for window in self.kontofux_windows() {
            window.show_toast(message);
        }
    }

    /// The cached current user preferences. `Settings` is small and `Copy`,
    /// so this is a cheap copy out of the cache rather than a borrow guard.
    pub(crate) fn settings(&self) -> kontofux_core::Settings {
        *self.imp().settings.borrow()
    }

    /// Makes `settings` the current preferences and saves them (in the
    /// background, see `crate::saver`). Called by the Preferences dialog on
    /// every change.
    ///
    /// Re-renders already-built labels of every open window, since they'd
    /// otherwise keep showing the old number formatting until some unrelated
    /// action rebuilt them. A changed language is only stored: it applies
    /// from the next start (see `i18n`).
    pub(crate) fn update_settings(&self, settings: kontofux_core::Settings) {
        if self.settings() == settings {
            return;
        }
        self.imp().settings.replace(settings);
        self.persist_settings(settings);
        crate::style::set_palette(settings.color_palette);
        for window in self.kontofux_windows() {
            window.refresh_for_settings_change();
        }
    }

    /// Stores the size and speed of the chipTAN flicker code the user chose
    /// in a TAN dialog, if they changed (saved in the background like every
    /// other setting; nothing else needs redrawing).
    pub(crate) fn set_flicker_settings(&self, flicker: kontofux_core::FlickerSettings) {
        let current = self.settings();
        if current.flicker == flicker {
            return;
        }
        let settings = kontofux_core::Settings { flicker, ..current };
        self.imp().settings.replace(settings);
        self.persist_settings(settings);
    }

    fn setup_gactions(&self) {
        // Closing every window (instead of `quit()`, which would stop the
        // main loop immediately) lets each window wait for pending saves or
        // ask about unsaved changes; the application then exits on its own
        // once no window and no pending save holds it.
        let quit_action = gio::ActionEntry::builder("quit")
            .activate(move |app: &Self, _, _| {
                for window in app.windows() {
                    window.close();
                }
            })
            .build();
        let about_action =
            gio::ActionEntry::builder("about").activate(move |app: &Self, _, _| app.show_about()).build();
        let preferences_action =
            gio::ActionEntry::builder("preferences").activate(move |app: &Self, _, _| app.show_preferences()).build();
        let shortcuts_action =
            gio::ActionEntry::builder("shortcuts").activate(move |app: &Self, _, _| app.show_shortcuts()).build();
        self.add_action_entries([quit_action, about_action, preferences_action, shortcuts_action]);
    }

    /// Settings are plain, unencrypted preferences independent of the
    /// database session, so this is available regardless of whether the
    /// user has unlocked (or even created) a database yet.
    ///
    /// The actions are exported on D-Bus, so they may run without any
    /// window: a dialog without a parent then shows as its own window.
    fn show_preferences(&self) {
        let dialog = KontofuxSettingsDialog::new(self);
        dialog.present(self.active_window().as_ref());
    }

    fn show_about(&self) {
        let about = adw::AboutDialog::builder()
            .application_name("Kontofux")
            .application_icon(APP_ID)
            .developer_name("Niklas Hoffmann")
            .version(VERSION)
            .developers(vec!["Niklas Hoffmann"])
            // Translators: Replace "translator-credits" with your name/username, and optionally an email or URL.
            .translator_credits(gettext("translator-credits"))
            .copyright("© 2026 Niklas Hoffmann")
            .license_type(gtk::License::Gpl30)
            .website("https://github.com/kontofux/kontofux")
            .issue_url("https://github.com/kontofux/kontofux/issues")
            .debug_info(self.bank_service().debug_info())
            .debug_info_filename("kontofux-debug-info.txt")
            .build();
        // The banking library is under the app's licence; the bank
        // directory's data is not (it stays with its source), nor is the font.
        about.add_legal_section(
            "kontofux-fints",
            Some("© 2025-2026 The Kontofux contributors"),
            gtk::License::Gpl30,
            None,
        );
        about.add_legal_section(
            &gettext("Bank Directory"),
            Some("© Die Deutsche Kreditwirtschaft"),
            gtk::License::Custom,
            Some(&gettext("Bank names and FinTS addresses are derived from the FinTS institute list of Die Deutsche Kreditwirtschaft. This data is not covered by Kontofux’s licence.")),
        );
        about.add_legal_section(
            crate::iban_font::FAMILY,
            Some(crate::iban_font::COPYRIGHT),
            gtk::License::Custom,
            Some(&gettext("The font IBANs are shown in is derived from Adwaita Mono and covered by the <a href=\"https://openfontlicense.org\">SIL Open Font License, version 1.1</a>.")),
        );

        about.present(self.active_window().as_ref());
    }

    /// The keyboard shortcuts. libadwaita 1.8 adds this action itself; the
    /// minimum, 1.7, doesn't (see `crate::shortcuts`).
    fn show_shortcuts(&self) {
        crate::shortcuts::present(self, self.active_window().as_ref());
    }
}
