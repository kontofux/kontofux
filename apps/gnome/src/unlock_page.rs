/* unlock_page.rs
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

// The pages of `KontofuxWindow` before the database is unlocked: the
// password page, the first-start setup page and the page for a missing
// database next to an earlier one's backups, their busy states and error
// messages, and the offer to restore the backup when the database file is
// damaged or missing.
//
// Unlocking and creating run the deliberately slow password key
// derivation on a worker thread (`App::unlock`, `App::create`). Passwords
// are copied out of their entries exactly once, into zeroize-on-drop
// memory, and the entries are cleared right away; only the unlocked data
// key is kept. The messages and password checks are
// `kontofux_app::unlock_page`.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};

use crate::plain_text::PlainDescriptionExt;
use crate::window::KontofuxWindow;
use kontofux_app::unlock_page::{
    missing_database_message, needs_weak_confirmation, password_strength, restore_backup_label,
    restore_backup_question, start_over_label, strength_text, validate_new_password, weak_password_warning,
    CreateError, FirstPage, NewPasswordError, PasswordStrength, RestoreReason, StartOverError,
};

impl KontofuxWindow {
    /// Wires the password and setup pages once.
    pub(crate) fn setup_unlock_pages(&self) {
        let imp = self.imp();

        let win = self.downgrade();
        imp.login_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.perform_login();
            }
        });
        let win = self.downgrade();
        imp.password_entry.connect_activate(move |_| {
            if let Some(w) = win.upgrade() {
                w.perform_login();
            }
        });
        let win = self.downgrade();
        imp.restore_backup_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.confirm_restore_backup(RestoreReason::Damaged);
            }
        });
        let win = self.downgrade();
        imp.recover_restore_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.confirm_restore_backup(RestoreReason::Missing);
            }
        });
        let win = self.downgrade();
        imp.recover_start_over_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.confirm_start_over();
            }
        });
        let message = missing_database_message();
        imp.recover_status_page.set_title(message.heading.as_deref().unwrap_or_default());
        imp.recover_status_page.set_plain_description(&message.body);
        imp.recover_restore_button.set_label(&restore_backup_label());
        imp.recover_start_over_button.set_label(&start_over_label());
        let win = self.downgrade();
        imp.show_database_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.show_database_file();
            }
        });
        let win = self.downgrade();
        imp.setup_button.connect_clicked(move |_| {
            if let Some(w) = win.upgrade() {
                w.perform_setup(false);
            }
        });
        prepare_strength(&imp.setup_strength_bar);
        let win = self.downgrade();
        imp.setup_password_entry.connect_changed(move |entry| {
            if let Some(w) = win.upgrade() {
                show_strength(&w.imp().setup_strength_bar, &w.imp().setup_strength_label, entry);
            }
        });

        // Deferred to the next main-loop iteration rather than done
        // inline: grabbing focus elsewhere from within this entry's own
        // "activate" handling is exactly the kind of reentrancy that
        // trips GTK's "did not receive a focus-out event" warning.
        let confirm_entry = imp.setup_confirm_entry.downgrade();
        imp.setup_password_entry.connect_activate(move |_| {
            let confirm_entry = confirm_entry.clone();
            glib::idle_add_local_once(move || {
                if let Some(entry) = confirm_entry.upgrade() {
                    entry.grab_focus();
                }
            });
        });
        let win = self.downgrade();
        imp.setup_confirm_entry.connect_activate(move |_| {
            if let Some(w) = win.upgrade() {
                w.perform_setup(false);
            }
        });
    }

    /// Shows the first page once it is decided on a worker (see
    /// `FirstPage`): the first start (nothing in the data directory) asks
    /// the user to choose a password, a missing database next to an
    /// earlier one's backups offers to restore or start over, every other
    /// start asks to unlock. Called once the window belongs to the
    /// application, and again when what decides it changed.
    pub(crate) fn show_first_page(&self) {
        let imp = self.imp();
        imp.stack.set_visible_child_name("starting");
        let deciding = self.app().core().first_page();
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let page = deciding.await;
            let Some(win) = weak_win.upgrade() else { return };
            let imp = win.imp();
            // The session started meanwhile (another window), or the
            // database locked: that page stays.
            if imp.stack.visible_child_name().as_deref() != Some("starting") || win.app().session().is_some() {
                return;
            }
            match page {
                FirstPage::Login => imp.stack.set_visible_child_name("login"),
                FirstPage::Setup => imp.stack.set_visible_child_name("setup"),
                FirstPage::Recover(left) => {
                    imp.recover_error_label.set_visible(false);
                    imp.recover_restore_button.set_visible(left.backup);
                    imp.stack.set_visible_child_name("recover");
                }
            }
        });
    }

    /// Asks whether to start over with an empty database next to an
    /// earlier one's leftovers, then moves them aside and shows the setup
    /// page.
    fn confirm_start_over(&self) {
        let plan = self.app().core().plan_start_over();
        let weak_win = self.downgrade();
        crate::widgets::ask(self, &plan.question(), move || {
            let Some(win) = weak_win.upgrade() else { return };
            let imp = win.imp();
            imp.recover_error_label.set_visible(false);
            imp.recover_restore_button.set_sensitive(false);
            imp.recover_start_over_button.set_sensitive(false);
            let moving = win.app().core().start_over(plan);
            let weak_win = win.downgrade();
            glib::spawn_future_local(async move {
                let result = moving.await;
                let Some(win) = weak_win.upgrade() else { return };
                let imp = win.imp();
                imp.recover_restore_button.set_sensitive(true);
                imp.recover_start_over_button.set_sensitive(true);
                match result {
                    Ok(()) => imp.stack.set_visible_child_name("setup"),
                    // Unlock it instead.
                    Err(StartOverError::DatabaseFound) => win.show_first_page(),
                    Err(error) => {
                        imp.recover_error_label.set_label(&error.message().body);
                        imp.recover_error_label.set_visible(true);
                    }
                }
            });
        });
    }

    /// Unlocks the database with the typed password on a worker thread.
    fn perform_login(&self) {
        let imp = self.imp();
        let password = crate::secure_text::read_text(&*imp.password_entry);
        imp.password_entry.set_text("");
        imp.login_error_label.set_visible(false);
        imp.restore_backup_button.set_visible(false);
        imp.show_database_button.set_visible(false);
        self.set_login_busy(true);

        let unlocking = self.app().core().unlock(password, self.still_open());
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result = unlocking.await;

            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.set_login_busy(false);
            match result {
                // The application's observer shows the session, and what
                // it found, in every window.
                Ok(_) => {}
                Err(error) => {
                    win.show_login_error(&error.message().body);
                    if error.is_damaged() {
                        // Where the file is, to save or report it.
                        win.imp().show_database_button.set_visible(true);
                        win.offer_backup();
                    }
                }
            }
        });
    }

    fn show_login_error(&self, message: &str) {
        let imp = self.imp();
        imp.password_entry.grab_focus();
        imp.login_error_label.set_label(message);
        imp.login_error_label.set_visible(true);
    }

    /// Asks, once the password's key is derived, whether this window
    /// still wants the database: not once it was closed meanwhile. Then
    /// nothing unlocks, as no window would show it.
    fn still_open(&self) -> impl FnOnce() -> bool + 'static {
        let weak_win = self.downgrade();
        // A closed window leaves the application, but may live on a little.
        move || weak_win.upgrade().is_some_and(|win| win.application().is_some())
    }

    /// Shows the "Restore Backup…" button if there is a backup to restore.
    fn offer_backup(&self) {
        let path = self.app().core().dirs().database_path();
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let exists = gio::spawn_blocking(move || kontofux_core::database_backup_exists(&path)).await;
            if let (Ok(true), Some(win)) = (exists, weak_win.upgrade()) {
                win.imp().restore_backup_button.set_visible(true);
            }
        });
    }

    /// Opens the folder of the database file in the file manager, with the
    /// file selected.
    fn show_database_file(&self) {
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(self.app().core().dirs().database_path())));
        launcher.open_containing_folder(Some(self), gio::Cancellable::NONE, |result| {
            if let Err(e) = result {
                log::warn!("Could not show the database file: {e}");
            }
        });
    }

    fn confirm_restore_backup(&self, reason: RestoreReason) {
        let weak_win = self.downgrade();
        crate::widgets::ask(self, &restore_backup_question(reason), move || {
            if let Some(win) = weak_win.upgrade() {
                win.restore_backup(reason);
            }
        });
    }

    /// Restores the backup; the password page then says how it went. A
    /// failure from the page of a missing database is shown there, where
    /// starting over stays possible.
    fn restore_backup(&self, reason: RestoreReason) {
        let imp = self.imp();
        imp.restore_backup_button.set_visible(false);
        imp.show_database_button.set_visible(false);
        imp.login_error_label.set_visible(false);
        imp.recover_error_label.set_visible(false);
        imp.recover_restore_button.set_sensitive(false);
        imp.recover_start_over_button.set_sensitive(false);
        let path = self.app().core().dirs().database_path();
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || kontofux_core::restore_database_backup(&path)).await;
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.imp().recover_restore_button.set_sensitive(true);
            win.imp().recover_start_over_button.set_sensitive(true);
            let restored = matches!(result, Ok(Ok(_)));
            if restored || reason == RestoreReason::Damaged {
                win.imp().stack.set_visible_child_name("login");
            }
            let show_failure = |message: &str| match reason {
                RestoreReason::Damaged => win.show_login_error(message),
                RestoreReason::Missing => {
                    win.imp().recover_error_label.set_label(message);
                    win.imp().recover_error_label.set_visible(true);
                }
            };
            match result {
                Ok(Ok(set_aside)) => {
                    // Below the data directory (in `backups/`).
                    let data_dir = win.app().core().dirs().app_data_dir().to_path_buf();
                    let kept = set_aside.as_ref().map(|path| path.strip_prefix(&data_dir).unwrap_or(path));
                    let message = match kept {
                        Some(kept) => gettext(
                            "The backup was restored; the damaged file was kept as “{file}”. Enter your password to open the backup.",
                        )
                        .replace("{file}", &kept.display().to_string()),
                        None => gettext("The backup was restored. Enter your password to open it."),
                    };
                    log::info!("Restored the database backup");
                    win.show_login_error(&message);
                }
                Ok(Err(e)) => {
                    log::error!("Failed to restore the database backup: {e}");
                    show_failure(&gettext("The backup could not be restored."));
                }
                Err(_) => {
                    log::error!("Failed to restore the database backup: the worker thread panicked");
                    show_failure(&gettext("The backup could not be restored."));
                }
            }
        });
    }

    /// Creates the database with the chosen password; a weak one only
    /// once the user `confirmed_weak` it.
    fn perform_setup(&self, confirmed_weak: bool) {
        let imp = self.imp();
        let password = crate::secure_text::read_text(&*imp.setup_password_entry);
        let confirm = crate::secure_text::read_text(&*imp.setup_confirm_entry);
        imp.setup_error_label.set_visible(false);

        if let Err(err) = validate_new_password(&password, &confirm) {
            let message = match err {
                NewPasswordError::Empty => gettext("Please enter a password."),
                NewPasswordError::Mismatch => gettext("Passwords do not match."),
            };
            self.show_setup_error(&message);

            // Deferred: see the comment on `set_login_busy`. Enter in
            // setup_confirm_entry can land in the Mismatch case below,
            // which would otherwise mutate/refocus that same entry from
            // within its own "activate" handling.
            let win = self.downgrade();
            glib::idle_add_local_once(move || {
                let Some(win) = win.upgrade() else {
                    return;
                };
                let imp = win.imp();
                match err {
                    NewPasswordError::Empty => {
                        imp.setup_password_entry.grab_focus();
                    }
                    NewPasswordError::Mismatch => {
                        imp.setup_confirm_entry.set_text("");
                        imp.setup_confirm_entry.grab_focus();
                    }
                }
            });
            return;
        }

        drop(confirm);
        if needs_weak_confirmation(&password, confirmed_weak) {
            drop(password);
            // Asked from the next main-loop iteration: Enter in the confirm
            // entry lands here from within its own handler.
            let win = self.downgrade();
            glib::idle_add_local_once(move || {
                let Some(win) = win.upgrade() else { return };
                let weak = win.downgrade();
                confirm_weak_password(&win, move || {
                    if let Some(win) = weak.upgrade() {
                        win.perform_setup(true);
                    }
                });
            });
            return;
        }
        // Clear both entries now rather than after creation, so the
        // password lingers in as few places as possible. Deferred like
        // `set_setup_busy`, since Enter in the confirm entry lands here from
        // within its own handler.
        let entries = (imp.setup_password_entry.downgrade(), imp.setup_confirm_entry.downgrade());
        glib::idle_add_local_once(move || {
            for entry in [entries.0.upgrade(), entries.1.upgrade()].into_iter().flatten() {
                entry.set_text("");
            }
        });
        self.set_setup_busy(true);

        let creating = self.app().core().create(password, self.still_open());
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result = creating.await;

            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.set_setup_busy(false);

            match result {
                Ok(_) => {}
                // The page for an earlier database's backups says why.
                Err(CreateError::LeftoversFound) => win.show_first_page(),
                Err(error) => win.show_setup_error(&error.message().body),
            }
        });
    }

    fn show_setup_error(&self, message: &str) {
        let imp = self.imp();
        imp.setup_error_label.set_label(message);
        imp.setup_error_label.set_visible(true);
    }

    /// Enables/disables the login form and shows progress on its button
    /// while a database unlock is running on the worker thread.
    ///
    /// `perform_login` calls this synchronously from within
    /// `password_entry`'s own "activate" handling when triggered by Enter,
    /// so disabling that same still-focused entry inline would be exactly
    /// the reentrancy that trips GTK's "did not receive a focus-out event"
    /// warning. Deferring to the next main-loop iteration sidesteps that.
    fn set_login_busy(&self, busy: bool) {
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else {
                return;
            };
            let imp = win.imp();
            imp.password_entry.set_sensitive(!busy);
            imp.login_button.set_sensitive(!busy);
            imp.login_button.set_label(&if busy { gettext("Unlocking…") } else { gettext("Unlock") });
        });
    }

    /// Enables/disables the setup form and shows progress on its button
    /// while a database creation is running on the worker thread.
    ///
    /// See the matching comment on `set_login_busy` for why this is
    /// deferred rather than run inline.
    fn set_setup_busy(&self, busy: bool) {
        let win = self.downgrade();
        glib::idle_add_local_once(move || {
            let Some(win) = win.upgrade() else {
                return;
            };
            let imp = win.imp();
            imp.setup_password_entry.set_sensitive(!busy);
            imp.setup_confirm_entry.set_sensitive(!busy);
            imp.setup_button.set_sensitive(!busy);
            imp.setup_button.set_label(&if busy { gettext("Creating…") } else { gettext("Create Database") });
        });
    }

    /// Switches from the password or setup page to the unlocked main view.
    pub(crate) fn show_main_view(&self) {
        // Whichever entry the user just submitted from still has keyboard
        // focus at this point. Move focus away *before* hiding its page:
        // switching the stack away while it's still focused relies on GTK
        // implicitly clearing focus as the widget unmaps, which is exactly
        // what trips the "did not receive a focus-out event" warning.
        self.grab_focus();

        let imp = self.imp();
        imp.login_error_label.set_visible(false);
        imp.restore_backup_button.set_visible(false);
        imp.show_database_button.set_visible(false);
        self.refresh(kontofux_app::change::Views::ALL);
        imp.stack.set_visible_child_name("main");
        self.update_adaptive_chrome();
        self.set_session_actions_enabled(true);
    }

    /// Switches to the password page after the database locked.
    pub(crate) fn show_locked_page(&self) {
        let imp = self.imp();
        imp.sync_button.set_visible(false);
        imp.login_error_label.set_visible(false);
        imp.stack.set_visible_child_name("login");
        self.update_adaptive_chrome();
        self.set_session_actions_enabled(false);
        imp.password_entry.grab_focus();
    }

    /// Tells the user that `count` payments were being sent when Kontofux
    /// stopped last time, so their outcome is unknown.
    pub(crate) fn report_interrupted_payments(&self, count: usize) {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Payment Outcome Unknown")),
            Some(
                &ngettext(
                    "Kontofux stopped while sending a payment. Check your account to see whether the bank executed it before you send it again.",
                    "Kontofux stopped while sending {n} payments. Check your account to see whether the bank executed them before you send them again.",
                    u32::try_from(count).unwrap_or(u32::MAX),
                )
                .replace("{n}", &count.to_string()),
            ),
        );
        dialog.add_response("close", &gettext("_Close"));
        dialog.add_response("orders", &gettext("_Payment Orders"));
        dialog.set_response_appearance("orders", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("orders"));
        dialog.set_close_response("close");
        let weak = self.downgrade();
        dialog.connect_response(Some("orders"), move |_, _| {
            if let Some(win) = weak.upgrade() {
                crate::payment_orders_view::present(&win);
            }
        });
        dialog.present(Some(self));
    }
}

/// Sets up a level bar for [`show_strength`]: one block per strength.
pub(crate) fn prepare_strength(bar: &gtk::LevelBar) {
    bar.set_mode(gtk::LevelBarMode::Discrete);
    bar.set_min_value(0.0);
    bar.set_max_value(4.0);
    // GTK colours a value up to "low" as low, up to "high" as high, then
    // full.
    bar.add_offset_value(gtk::LEVEL_BAR_OFFSET_LOW, 1.0);
    bar.add_offset_value(gtk::LEVEL_BAR_OFFSET_HIGH, 3.0);
    bar.add_offset_value(gtk::LEVEL_BAR_OFFSET_FULL, 4.0);
    bar.update_property(&[gtk::accessible::Property::Label(&gettext("Password strength"))]);
}

/// Shows how strong the password in `entry` is (nothing while it is
/// empty); the text of a weak one in the error colour, a warning.
pub(crate) fn show_strength(bar: &gtk::LevelBar, label: &gtk::Label, entry: &impl IsA<gtk::Editable>) {
    let password = crate::secure_text::read_text(entry);
    let strength = (!password.is_empty()).then(|| password_strength(&password));
    bar.set_visible(strength.is_some());
    label.set_visible(strength.is_some());
    if let Some(strength) = strength {
        bar.set_value(f64::from(strength as u8 + 1));
        label.set_text(&strength_text(strength));
        let weak = strength == PasswordStrength::Weak;
        // Dimmed, the error colour would be hard to read.
        for (class, on) in [("error", weak), ("dim-label", !weak)] {
            if on {
                label.add_css_class(class);
            } else {
                label.remove_css_class(class);
            }
        }
    }
}

/// Asks whether to use a weak password anyway; `on_use` runs if so.
pub(crate) fn confirm_weak_password(parent: &impl IsA<gtk::Widget>, on_use: impl Fn() + 'static) {
    crate::widgets::ask(parent, &weak_password_warning(), on_use);
}
