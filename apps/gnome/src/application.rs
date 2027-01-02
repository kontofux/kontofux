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

// The GTK application: holds the application without a toolkit
// (`kontofux_app::application::App`), gives it GLib's main loop, timers
// and session services (`GtkHost`), and forwards what it announces to the
// windows (`WindowsObserver`). It keeps what is GTK's: the actions, About,
// Preferences, the windows, and the desktop's notifications that lock the
// database (`crate::auto_lock`).

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::Database;

use crate::auto_lock::SleepWatch;
use crate::bank_service::GtkBankShell;
use crate::config::{APP_ID, RESOURCE_BASE_PATH};
use crate::settings_dialog::KontofuxSettingsDialog;
use crate::KontofuxWindow;
use kontofux_app::application::{App, AppObserver, Notice, SaveFinished, StartSettings, Unlocked};
use kontofux_app::bank_service::BankService;
use kontofux_app::change::{Changed, Touched};
use kontofux_app::host::{Host, KeepAlive, LocalFuture, SessionEndInhibitor, TimerId};
pub(crate) use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::paths::AppDirs;
use kontofux_app::session::Session;
pub(crate) use kontofux_app::undo::{UndoOutcome, UndoToken};
use kontofux_app::VERSION;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct KontofuxApplication {
        /// The application without a toolkit: settings, the session, the
        /// savers, undo, the analysis, locking. Set once, in `new`.
        pub(super) core: OnceCell<App>,

        /// Forwards what `core` announces to the windows; `core` holds it
        /// only weakly.
        pub(super) observer: OnceCell<Rc<dyn AppObserver>>,

        /// Runs bank operations in the bank helper, asking and showing
        /// progress through `crate::bank_service`. Set once, in `new`.
        pub(super) bank_service: OnceCell<Rc<BankService>>,

        /// Locks before the computer suspends; see `crate::auto_lock`.
        pub(crate) sleep_watch: RefCell<Option<SleepWatch>>,
        /// The actions disabled while a remote activation is emitted
        /// (`crate::remote_actions`), innermost last.
        pub(crate) remote: RefCell<Vec<crate::remote_actions::Disabled>>,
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
            obj.connect_query_end(|app| app.core().session_ending());
        }
    }

    impl ApplicationImpl for KontofuxApplication {
        // Remote activations (over the session bus) of actions do nothing:
        // see `crate::remote_actions`.
        fn before_emit(&self, platform_data: &glib::Variant) {
            let application = self.obj();
            let mut groups: Vec<gio::ActionMap> = vec![application.clone().upcast()];
            groups.extend(
                application.windows().into_iter().filter_map(|window| window.dynamic_cast::<gio::ActionMap>().ok()),
            );
            let disabled = crate::remote_actions::disable_all(groups.iter(), crate::remote_actions::ALLOWED);
            self.remote.borrow_mut().push(disabled);
            self.parent_before_emit(platform_data);
        }

        fn after_emit(&self, platform_data: &glib::Variant) {
            self.parent_after_emit(platform_data);
            if let Some(disabled) = self.remote.borrow_mut().pop() {
                disabled.restore();
            }
        }

        fn startup(&self) {
            self.parent_startup();
            crate::iban_font::load_installed();
            // Copies left by a crash (see `kontofux_platform::documents`).
            if let Some(dir) = self.obj().core().dirs().opened_documents_dir() {
                kontofux_platform::documents::remove_copies(&dir);
            }
            crate::auto_lock::watch_session(&self.obj());
            crate::style::ensure_loaded();
            crate::style::set_palette(self.obj().settings().color_palette);
        }

        fn shutdown(&self) {
            // Closing the windows waits for saves, so one is still running
            // or due only if the desktop session ended without waiting (see
            // `App::session_ending`); it may not leave much time, so this
            // comes first.
            let core = self.obj().core().clone();
            core.shutdown();
            self.sleep_watch.take();
            // Decrypted copies of documents the user viewed.
            if let Some(dir) = core.dirs().opened_documents_dir() {
                kontofux_platform::documents::remove_copies(&dir);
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

/// GLib's main loop, timers and the desktop session's services, for the
/// application without a toolkit.
struct GtkHost {
    app: glib::WeakRef<KontofuxApplication>,
    /// The timers that haven't fired, by the id `App` knows them by.
    timers: Rc<RefCell<HashMap<u64, glib::SourceId>>>,
    last_timer: Cell<u64>,
}

impl Host for GtkHost {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn spawn(&self, future: LocalFuture) {
        glib::spawn_future_local(future);
    }

    fn call_later(&self, delay: Duration, callback: Box<dyn FnOnce()>) -> TimerId {
        let id = self.last_timer.get() + 1;
        self.last_timer.set(id);
        let timers = Rc::clone(&self.timers);
        let source = glib::timeout_add_local_once(delay, move || {
            // Spent: forgotten before the callback may set another one.
            timers.borrow_mut().remove(&id);
            callback();
        });
        self.timers.borrow_mut().insert(id, source);
        TimerId::new(id)
    }

    fn cancel(&self, timer: TimerId) {
        let source = self.timers.borrow_mut().remove(&timer.get());
        if let Some(source) = source {
            source.remove();
        }
    }

    fn call_when_idle(&self, callback: Box<dyn FnOnce()>) {
        glib::idle_add_local_once(callback);
    }

    fn keep_alive(&self) -> KeepAlive {
        match self.app.upgrade() {
            Some(app) => KeepAlive::new(app.hold()),
            // Gone with the process: nothing left to keep.
            None => KeepAlive::new(()),
        }
    }

    fn inhibit_session_end(&self, reason: String) -> Option<SessionEndInhibitor> {
        let app = self.app.upgrade()?;
        let window = app.active_window();
        let cookie = app.inhibit(window.as_ref(), gtk::ApplicationInhibitFlags::LOGOUT, Some(&reason));
        // 0: the desktop offers no way to wait.
        NonZeroU32::new(cookie).map(|cookie| SessionEndInhibitor::new(cookie.get().into()))
    }

    fn release_session_end(&self, inhibitor: SessionEndInhibitor) {
        if let (Some(app), Ok(cookie)) = (self.app.upgrade(), u32::try_from(inhibitor.get())) {
            app.uninhibit(cookie);
        }
    }
}

/// Shows in every window what the application announces.
struct WindowsObserver {
    app: glib::WeakRef<KontofuxApplication>,
}

impl WindowsObserver {
    fn windows(&self) -> Vec<KontofuxWindow> {
        self.app.upgrade().map(|app| app.kontofux_windows()).unwrap_or_default()
    }
}

impl AppObserver for WindowsObserver {
    /// Shows the session in every window; what it found left from the last
    /// run is told once, in the window the user is in (the one that just
    /// unlocked it).
    fn session_started(&self, unlocked: Unlocked) {
        let windows = self.windows();
        for window in &windows {
            window.show_main_view();
        }
        let active = self.app.upgrade().and_then(|app| app.active_window()).and_downcast::<KontofuxWindow>();
        let Some(window) = active.or_else(|| windows.first().cloned()) else { return };
        if unlocked.interrupted_payments > 0 {
            window.report_interrupted_payments(unlocked.interrupted_payments);
        }
        if let Some(restored) = &unlocked.restored {
            window.report_restored(restored);
        }
        if let Some(converted) = &unlocked.converted {
            window.report_converted(converted);
        }
    }

    fn database_changed(&self, change: Changed) {
        for window in self.windows() {
            window.database_changed(&change);
        }
    }

    fn analysis_published(&self, touched: Touched) {
        for window in self.windows() {
            window.analysis_changed(&touched);
        }
    }

    /// Shows or clears the failure banner, and completes window closes
    /// that were waiting for pending changes to reach the disk.
    fn save_finished(&self, save: SaveFinished) {
        for window in self.windows() {
            window.set_save_failure(save.failure);
            if save.saver_idle {
                window.close_if_waiting_for_save(save.succeeded);
            }
        }
    }

    /// Re-renders already-built labels of every open window, since they'd
    /// otherwise keep showing the old number and date formats until some
    /// unrelated action rebuilt them, and the dates in open forms.
    fn settings_changed(&self, settings: kontofux_core::Settings) {
        crate::style::set_palette(settings.color_palette);
        crate::date_row::restyle_all();
        for window in self.windows() {
            window.refresh_for_settings_change();
        }
    }

    /// The notice stays until dismissed, next to the banner that names the
    /// cause.
    fn lock_refused(&self) {
        for window in self.windows() {
            window.show_lock_refused();
        }
    }

    /// Closes open dialogs and clears every view (a restore then shows
    /// that it runs); then removes the decrypted copies of documents the
    /// user viewed.
    fn locked(&self, trigger: LockTrigger) {
        for window in self.windows() {
            window.show_locked();
            if trigger == LockTrigger::Restore {
                window.show_restoring(true);
            }
        }
        let dir = self.app.upgrade().and_then(|app| app.core().dirs().opened_documents_dir());
        if let Some(dir) = dir {
            glib::spawn_future_local(async move {
                if gio::spawn_blocking(move || kontofux_platform::documents::remove_copies(&dir)).await.is_err() {
                    log::warn!("Removing opened documents failed unexpectedly");
                }
            });
        }
    }

    fn notice(&self, notice: Notice) {
        let message = notice.message().body;
        for window in self.windows() {
            // Preferences that could not be saved: where the user is looking.
            let dialog = (notice == Notice::SettingsNotSaved)
                .then(|| window.visible_dialog().and_downcast::<KontofuxSettingsDialog>())
                .flatten();
            match dialog {
                Some(dialog) => dialog.show_toast(&message),
                None => window.show_toast(&message),
            }
        }
    }
}

impl KontofuxApplication {
    /// `dirs` says where the files are, `settings` are the preferences as
    /// loaded at startup.
    pub fn new(application_id: &str, flags: &gio::ApplicationFlags, dirs: AppDirs, settings: StartSettings) -> Self {
        let app: Self = glib::Object::builder()
            .property("application-id", application_id)
            .property("flags", flags)
            .property("resource-base-path", RESOURCE_BASE_PATH)
            .build();
        let host = GtkHost { app: app.downgrade(), timers: Rc::default(), last_timer: Cell::new(0) };
        let core = App::new(Rc::new(host), dirs, settings);
        let observer: Rc<dyn AppObserver> = Rc::new(WindowsObserver { app: app.downgrade() });
        // For the whole run: the observer goes with the application.
        let _ = core.add_observer(&observer);
        let bank_service = BankService::new(&core, Rc::new(GtkBankShell::new(&app)));
        let imp = app.imp();
        assert!(
            imp.core.set(core).is_ok()
                && imp.observer.set(observer).is_ok()
                && imp.bank_service.set(bank_service).is_ok(),
            "a new application"
        );
        app
    }

    /// The application without a toolkit.
    pub(crate) fn core(&self) -> &App {
        self.imp().core.get().expect("set in KontofuxApplication::new")
    }

    /// The current unlocked-database session, if the database is unlocked
    /// (see [`App::session`]).
    pub(crate) fn session(&self) -> Ref<'_, Option<Session>> {
        self.core().session()
    }

    /// What `read` reads from the session's database; `None` while the
    /// database is locked (see [`App::with_database`]).
    pub(crate) fn with_database<R>(&self, read: impl FnOnce(&Database) -> R) -> Option<R> {
        self.core().with_database(read)
    }

    /// The current user preferences (see [`App::settings`]).
    pub(crate) fn settings(&self) -> kontofux_core::Settings {
        self.core().settings()
    }

    /// The newest report analysis, if one was built for this session yet.
    pub(crate) fn analysis(&self) -> Option<Arc<kontofux_core::reports::Analysis>> {
        self.core().analysis()
    }

    pub(crate) fn kontofux_windows(&self) -> Vec<KontofuxWindow> {
        self.windows().into_iter().filter_map(|window| window.downcast::<KontofuxWindow>().ok()).collect()
    }

    /// The application's bank service.
    pub(crate) fn bank_service(&self) -> &Rc<BankService> {
        self.imp().bank_service.get().expect("set in KontofuxApplication::new")
    }

    /// Called by the bank service when an operation (and its helper
    /// process) has ended: completes window closes that were waiting for
    /// it. A lock that waited for it follows (the service's hold ended).
    pub(crate) fn on_bank_operation_finished(&self) {
        for window in self.kontofux_windows() {
            window.close_if_waiting_for_bank_operation();
        }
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

    /// The Preferences, showing the page named `name` (e.g. "backups").
    pub(crate) fn show_preferences_page(&self, name: &str) {
        let dialog = KontofuxSettingsDialog::new(self);
        dialog.set_visible_page_name(name);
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
