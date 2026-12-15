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
// password page and the first-start setup page, their busy states and
// error messages, and the offer to restore the backup when the database
// file is damaged.
//
// Unlocking and creating run the deliberately slow password key
// derivation, so they run on a worker thread. Passwords are copied out of
// their entries exactly once, into zeroize-on-drop memory, and the entries
// are cleared right away; only the unlocked data key is kept.

use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::DatabaseError;

use crate::paths::database_path;
use crate::window::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::session::Session;

impl KontofuxWindow {
    /// Wires the password and setup pages once.
    pub(crate) fn setup_unlock_pages(&self) {
        let imp = self.imp();
        // First start (no database file yet) asks the user to choose a
        // password; every subsequent start asks them to unlock instead.
        let initial_page = if database_path().exists() { "login" } else { "setup" };
        imp.stack.set_visible_child_name(initial_page);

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
                w.confirm_restore_backup();
            }
        });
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

    /// Unlocks the database with the typed password on a worker thread.
    fn perform_login(&self) {
        let imp = self.imp();
        let password = crate::secure_text::read_text(&*imp.password_entry);
        imp.password_entry.set_text("");
        imp.login_error_label.set_visible(false);
        imp.restore_backup_button.set_visible(false);
        imp.show_database_button.set_visible(false);
        self.set_login_busy(true);

        let path = database_path();
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || kontofux_core::open_database(&path, &password)).await;

            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.set_login_busy(false);
            match result {
                Ok(Ok(unlocked)) => win.start_session(unlocked),
                Ok(Err(e)) => {
                    log::warn!("Failed to unlock database: {e}");
                    let damaged = matches!(e, DatabaseError::NotADatabase | DatabaseError::Corrupted(_));
                    if damaged {
                        // Where the file is, to save or report it.
                        let message = format!(
                            "{}\n{}",
                            unlock_error_message(&e),
                            gettext("The file is “{path}”.").replace("{path}", &database_path().display().to_string())
                        );
                        win.show_login_error(&message);
                        win.imp().show_database_button.set_visible(true);
                        win.offer_backup();
                    } else {
                        win.show_login_error(&unlock_error_message(&e));
                    }
                }
                Err(_) => {
                    log::error!("Failed to unlock database: the worker thread panicked");
                    win.show_login_error(&gettext("The database could not be opened."));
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

    /// Makes the just-opened database the session.
    fn start_session(&self, unlocked: kontofux_core::UnlockedDatabase) {
        let referenced = unlocked.database.referenced_blobs();
        let app = self.app();
        app.set_session(Session {
            database: Arc::new(unlocked.database),
            key: Arc::new(unlocked.key),
            file: Arc::new(unlocked.file),
        });
        // Payments the app stopped sending last time: their outcome is
        // unknown, never resent.
        let interrupted = app.try_mutate(Change::Hidden, |db| {
            let recovered = db.recover_interrupted_payments(kontofux_core::Timestamp::now());
            if recovered.is_empty() {
                Err(())
            } else {
                Ok(recovered.len())
            }
        });
        // Logins a bank setup left behind when the app stopped before it
        // finished: nothing refers to them any more.
        let unused = app.try_mutate(Change::Hidden, |db| match kontofux_banking_app::login_states::remove_unused(db) {
            0 => Err(()),
            removed => Ok(removed),
        });
        if let Some(Ok(removed)) = unused {
            log::info!("Removed {removed} bank login(s) no connection uses");
        }
        collect_attachment_garbage(referenced);
        if let Some(Ok(count)) = interrupted {
            self.report_interrupted_payments(count);
        }
    }

    /// Shows the "Restore Backup…" button if there is a backup to restore.
    fn offer_backup(&self) {
        let path = database_path();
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
        let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(database_path())));
        launcher.open_containing_folder(Some(self), gio::Cancellable::NONE, |result| {
            if let Err(e) = result {
                log::warn!("Could not show the database file: {e}");
            }
        });
    }

    fn confirm_restore_backup(&self) {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Restore the Backup?")),
            Some(&gettext(
                "The database file is damaged. Kontofux keeps a backup of the database as it was when you last started working with it. Changes made after that are not in the backup.\n\nThe damaged file is kept next to the database, so nothing is deleted.",
            )),
        );
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("restore", &gettext("_Restore Backup"));
        dialog.set_response_appearance("restore", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak_win = self.downgrade();
        dialog.connect_response(Some("restore"), move |_, _| {
            if let Some(win) = weak_win.upgrade() {
                win.restore_backup();
            }
        });
        dialog.present(Some(self));
    }

    fn restore_backup(&self) {
        let imp = self.imp();
        imp.restore_backup_button.set_visible(false);
        imp.show_database_button.set_visible(false);
        imp.login_error_label.set_visible(false);
        let path = database_path();
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || kontofux_core::restore_database_backup(&path)).await;
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(set_aside)) => {
                    let message = match set_aside.as_ref().and_then(|path| path.file_name()) {
                        Some(name) => gettext(
                            "The backup was restored; the damaged file was kept as “{file}”. Enter your password to open the backup.",
                        )
                        .replace("{file}", &name.to_string_lossy()),
                        None => gettext("The backup was restored. Enter your password to open it."),
                    };
                    log::info!("Restored the database backup");
                    win.show_login_error(&message);
                }
                Ok(Err(e)) => {
                    log::error!("Failed to restore the database backup: {e}");
                    win.show_login_error(&gettext("The backup could not be restored."));
                }
                Err(_) => {
                    log::error!("Failed to restore the database backup: the worker thread panicked");
                    win.show_login_error(&gettext("The backup could not be restored."));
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
        if !confirmed_weak && password_strength(&password) == PasswordStrength::Weak {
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

        let path = database_path();
        // Demo data (dev mode only) ends today.
        let demo_data_until = kontofux_app::dev_mode::is_dev_mode().then(kontofux_app::dates::today);
        let weak_win = self.downgrade();
        glib::spawn_future_local(async move {
            let result =
                gio::spawn_blocking(move || kontofux_core::create_database(&path, &password, demo_data_until)).await;

            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.set_setup_busy(false);

            match result {
                Ok(Ok(unlocked)) => win.start_session(unlocked),
                Ok(Err(DatabaseError::Locked)) => {
                    win.show_setup_error(&unlock_error_message(&DatabaseError::Locked));
                }
                Ok(Err(e)) => {
                    log::error!("Failed to create database: {e}");
                    win.show_setup_error(&gettext("Could not create the database. Please try again."));
                }
                Err(_) => {
                    log::error!("Failed to create database: the worker thread panicked");
                    win.show_setup_error(&gettext("Could not create the database. Please try again."));
                }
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
    fn report_interrupted_payments(&self, count: usize) {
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

/// Removes attachment blobs the just unlocked database doesn't refer to
/// (left by a crash before a save, or by removed statements), on a worker
/// thread. Only old ones: a statement stored while this runs is not in
/// `referenced`; see `kontofux_core::BlobStore::collect_garbage`.
fn collect_attachment_garbage(referenced: std::collections::HashSet<kontofux_core::BlobId>) {
    glib::spawn_future_local(async move {
        let report = gio::spawn_blocking(move || {
            crate::paths::attachment_store().collect_garbage(&referenced, std::time::SystemTime::now())
        })
        .await;
        match report {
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
    });
}

/// The login page's message for a failed unlock.
pub(crate) fn unlock_error_message(error: &DatabaseError) -> String {
    match error {
        DatabaseError::WrongPassword => gettext("Incorrect password. Please try again."),
        DatabaseError::EmptyPassword => gettext("Please enter a password."),
        DatabaseError::UnsupportedVersion(_) => {
            gettext("This database was saved by a newer version of Kontofux. Please update Kontofux to open it.")
        }
        DatabaseError::NotADatabase | DatabaseError::Corrupted(_) => {
            gettext("The database file is damaged and can’t be opened.")
        }
        DatabaseError::Io { .. } => gettext("The database file could not be read."),
        DatabaseError::Locked => gettext("The database is already open in another Kontofux window or session."),
        _ => gettext("The database could not be opened."),
    }
}

/// How hard a password is to guess, roughly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PasswordStrength {
    /// Shorter than [`MIN_PASSWORD_LEN`] or easy to guess: accepted only
    /// after the user confirmed it.
    Weak,
    Fair,
    Good,
    Strong,
}

/// Passwords shorter than this count as weak.
pub(crate) const MIN_PASSWORD_LEN: usize = 8;

/// A simple estimate from length and kinds of characters: the bits a
/// random password of that length from those kinds would have. Overrates
/// words and patterns, so it only warns, it never refuses; the database
/// key derivation (Argon2id) makes every guess slow.
pub(crate) fn password_strength(password: &str) -> PasswordStrength {
    let length = password.chars().count();
    if length < MIN_PASSWORD_LEN {
        return PasswordStrength::Weak;
    }
    // Each kind of character present widens the alphabet a guesser must
    // try: lower and upper case letters, digits, everything else.
    let kinds = [char::is_lowercase, char::is_uppercase, char::is_numeric, |c: char| !c.is_alphanumeric()];
    let pool: u32 =
        kinds.iter().zip([26, 26, 10, 33]).filter(|(is, _)| password.chars().any(is)).map(|(_, size)| size).sum();
    let bits = length as f64 * f64::from(pool.max(2)).log2();
    match bits {
        bits if bits < 40.0 => PasswordStrength::Weak,
        bits if bits < 60.0 => PasswordStrength::Fair,
        bits if bits < 80.0 => PasswordStrength::Good,
        _ => PasswordStrength::Strong,
    }
}

fn strength_text(strength: PasswordStrength) -> String {
    match strength {
        PasswordStrength::Weak => gettext("Weak password"),
        PasswordStrength::Fair => gettext("Fair password"),
        PasswordStrength::Good => gettext("Good password"),
        PasswordStrength::Strong => gettext("Strong password"),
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
/// empty).
pub(crate) fn show_strength(bar: &gtk::LevelBar, label: &gtk::Label, entry: &impl IsA<gtk::Editable>) {
    let strength = crate::secure_text::with_text(entry, |text| (!text.is_empty()).then(|| password_strength(text)));
    bar.set_visible(strength.is_some());
    label.set_visible(strength.is_some());
    if let Some(strength) = strength {
        bar.set_value(f64::from(strength as u8 + 1));
        label.set_text(&strength_text(strength));
    }
}

/// Asks whether to use a weak password anyway; `on_use` runs if so.
pub(crate) fn confirm_weak_password(parent: &impl IsA<gtk::Widget>, on_use: impl Fn() + 'static) {
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Use a Weak Password?")),
        Some(
            &gettext(
                "This password is easy to guess. Everything in Kontofux, including remembered bank PINs, is only as safe as it. A good password has at least {n} characters; several unrelated words make one that is easy to remember.",
            )
            .replace("{n}", &MIN_PASSWORD_LEN.to_string()),
        ),
    );
    dialog.add_response("change", &gettext("_Choose Another"));
    dialog.add_response("use", &gettext("_Use Anyway"));
    dialog.set_response_appearance("use", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("change"));
    dialog.set_close_response("change");
    dialog.connect_response(Some("use"), move |_, _| on_use());
    dialog.present(Some(parent));
}

/// Why a candidate new password was rejected before it ever reaches
/// `kontofux_core` (creating a database or changing its password).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewPasswordError {
    Empty,
    Mismatch,
}

/// Validates a password chosen on the setup page against its confirmation.
///
/// Deliberately GTK-free (plain `&str` in, no widgets) so it can be unit
/// tested without a display; the callers (`perform_setup`, the password
/// change dialog) turn the result into UI feedback.
pub(crate) fn validate_new_password(password: &str, confirm: &str) -> Result<(), NewPasswordError> {
    if password.is_empty() {
        return Err(NewPasswordError::Empty);
    }
    if password != confirm {
        return Err(NewPasswordError::Mismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlock_errors_get_distinct_messages() {
        use kontofux_core::{Corruption, FormatVersion, IoAction};

        let wrong = unlock_error_message(&DatabaseError::WrongPassword);
        let damaged = unlock_error_message(&DatabaseError::Corrupted(Corruption::Payload));
        let newer = unlock_error_message(&DatabaseError::UnsupportedVersion(FormatVersion::Schema(99)));
        let unreadable = unlock_error_message(&DatabaseError::Io {
            action: IoAction::Read,
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        });

        let locked = unlock_error_message(&DatabaseError::Locked);

        assert_eq!(wrong, "Incorrect password. Please try again.");
        assert_eq!(unlock_error_message(&DatabaseError::NotADatabase), damaged);
        assert_eq!(unlock_error_message(&DatabaseError::Corrupted(Corruption::Header)), damaged, "not wrong password");
        let all = [&wrong, &damaged, &newer, &unreadable, &locked];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn short_or_simple_passwords_are_weak_and_long_ones_strong() {
        for weak in ["a", "hunter2", "password", "12345678901", "Abc1!"] {
            assert_eq!(password_strength(weak), PasswordStrength::Weak, "{weak}");
        }
        assert_eq!(password_strength("Passw0rd!"), PasswordStrength::Fair);
        assert_eq!(password_strength("correct horse battery staple"), PasswordStrength::Strong);
        assert!(password_strength("Tr0ub4dour&3x!") >= PasswordStrength::Good);
        // Characters, not bytes: seven umlauts are still short.
        assert_eq!(password_strength("äöüäöüä"), PasswordStrength::Weak);
    }

    #[test]
    fn validate_new_password_accepts_matching_non_empty_passwords() {
        assert_eq!(validate_new_password("hunter2", "hunter2"), Ok(()));
    }

    #[test]
    fn validate_new_password_rejects_empty_password() {
        assert_eq!(validate_new_password("", ""), Err(NewPasswordError::Empty));
    }

    #[test]
    fn validate_new_password_rejects_empty_password_even_if_confirm_is_also_set() {
        // An empty password should be reported as "empty", not "mismatch",
        // even though technically "" != "something" too.
        assert_eq!(validate_new_password("", "something"), Err(NewPasswordError::Empty));
    }

    #[test]
    fn validate_new_password_rejects_mismatched_passwords() {
        assert_eq!(validate_new_password("hunter2", "hunter3"), Err(NewPasswordError::Mismatch));
    }
}
