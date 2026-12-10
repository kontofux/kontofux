/* password_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Change Password…": asks for the current password and the new one twice,
// makes a new data key wrapped with the new password on a worker thread
// (`kontofux_core::change_password`, two slow key derivations), puts the new
// key into the session and saves. The change is on disk only once that save
// succeeded (it replaces the file atomically, and the backup with it);
// until then the file still opens with the old password, which the dialog
// says if the save fails. Attachments are unaffected (each has its own key,
// stored in the database).
//
// Passwords are read from the entries without extra copies (`secure_text`),
// the entries are emptied right away, and the worker drops (wipes) them
// once the key is derived.

use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::DatabaseError;
use zeroize::Zeroizing;

use crate::application::KontofuxApplication;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::unlock_page::{
    confirm_weak_password, password_strength, prepare_strength, show_strength, validate_new_password, NewPasswordError,
    PasswordStrength,
};
use crate::KontofuxWindow;

struct PasswordDialog {
    dialog: adw::Dialog,
    current: adw::PasswordEntryRow,
    new: adw::PasswordEntryRow,
    confirm: adw::PasswordEntryRow,
    error: gtk::Label,
    strength_bar: gtk::LevelBar,
    strength_label: gtk::Label,
    change: gtk::Button,
    window: glib::WeakRef<KontofuxWindow>,
}

/// Opens the dialog over `window`; does nothing while the database is
/// locked.
pub(crate) fn present(window: &KontofuxWindow) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    if app.session().is_none() {
        return;
    }
    let this = Rc::new(PasswordDialog::build(window));
    this.connect();
    this.dialog.present(Some(window));
}

impl PasswordDialog {
    fn build(window: &KontofuxWindow) -> Self {
        let dialog = adw::Dialog::new();
        dialog.set_title(&gettext("Change Password"));
        dialog.set_content_width(420);

        let current = plain_text::password_entry_row(&gettext("Current Password"));
        let new = plain_text::password_entry_row(&gettext("New Password"));
        let confirm = plain_text::password_entry_row(&gettext("Confirm New Password"));

        let group = adw::PreferencesGroup::new();
        group.set_plain_description(&gettext(
            "Your database and its stored statements stay encrypted; only the password that unlocks them changes. There is no way to recover a forgotten password.",
        ));
        group.add(&current);
        group.add(&new);
        group.add(&confirm);
        // Below the rows.
        let strength_bar = gtk::LevelBar::new();
        strength_bar.set_margin_top(12);
        strength_bar.set_visible(false);
        prepare_strength(&strength_bar);
        let strength_label = gtk::Label::new(None);
        strength_label.set_xalign(0.0);
        strength_label.add_css_class("caption");
        strength_label.add_css_class("dim-label");
        strength_label.set_visible(false);
        group.add(&strength_bar);
        group.add(&strength_label);

        let error = gtk::Label::new(None);
        error.set_use_markup(false);
        error.set_wrap(true);
        error.set_xalign(0.0);
        error.add_css_class("error");
        error.set_visible(false);

        let change = gtk::Button::with_mnemonic(&gettext("_Change Password"));
        change.add_css_class("suggested-action");
        change.add_css_class("pill");
        change.set_halign(gtk::Align::Center);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.set_margin_top(12);
        content.set_margin_bottom(24);
        content.set_margin_start(24);
        content.set_margin_end(24);
        content.append(&group);
        content.append(&error);
        content.append(&change);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&content));
        dialog.set_child(Some(&toolbar));
        dialog.set_default_widget(Some(&change));
        dialog.set_focus(Some(&current));

        Self { dialog, current, new, confirm, error, strength_bar, strength_label, change, window: window.downgrade() }
    }

    fn connect(self: &Rc<Self>) {
        // The button, and Enter in any entry (it's the default widget).
        // Deferred: from Enter this runs inside the focused entry's own
        // "activate" handling, which must not empty or disable that entry
        // (see `KontofuxWindow::set_login_busy`).
        let weak = Rc::downgrade(self);
        self.change.connect_clicked(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.submit(false);
                }
            });
        });
        let weak = Rc::downgrade(self);
        self.new.connect_changed(move |entry| {
            if let Some(this) = weak.upgrade() {
                show_strength(&this.strength_bar, &this.strength_label, entry);
            }
        });
        for row in [&self.current, &self.new, &self.confirm] {
            row.set_activates_default(true);
        }
        // Keeps the controller alive as long as the dialog is open.
        let keep = std::cell::RefCell::new(Some(Rc::clone(self)));
        self.dialog.connect_closed(move |_| {
            keep.borrow_mut().take();
        });
    }

    fn show_error(&self, message: &str, focus: &adw::PasswordEntryRow) {
        self.error.set_label(message);
        self.error.set_visible(true);
        focus.grab_focus();
    }

    fn set_busy(&self, busy: bool) {
        self.change.set_sensitive(!busy);
        self.dialog.set_can_close(!busy);
        for row in [&self.current, &self.new, &self.confirm] {
            row.set_sensitive(!busy);
        }
    }

    /// Changes the password; to a weak one only once the user
    /// `confirmed_weak` it.
    fn submit(self: &Rc<Self>, confirmed_weak: bool) {
        if !self.change.is_sensitive() {
            return;
        }
        self.error.set_visible(false);
        let current = crate::secure_text::read_text(&self.current);
        let new = crate::secure_text::read_text(&self.new);
        let checked = crate::secure_text::with_text(&self.confirm, |confirm| validate_new_password(&new, confirm));
        if current.is_empty() {
            self.show_error(&gettext("Please enter your current password."), &self.current);
            return;
        }
        if let Err(problem) = checked {
            match problem {
                NewPasswordError::Empty => self.show_error(&gettext("Please enter a new password."), &self.new),
                NewPasswordError::Mismatch => {
                    self.confirm.set_text("");
                    self.show_error(&gettext("The new passwords do not match."), &self.confirm);
                }
            }
            return;
        }
        if !confirmed_weak && password_strength(&new) == PasswordStrength::Weak {
            let weak = Rc::downgrade(self);
            confirm_weak_password(&self.dialog, move || {
                if let Some(this) = weak.upgrade() {
                    this.submit(true);
                }
            });
            return;
        }
        for row in [&self.current, &self.new, &self.confirm] {
            row.set_text("");
        }
        self.set_busy(true);
        let this = Rc::clone(self);
        glib::spawn_future_local(async move { this.change_password(current, new).await });
    }

    /// Runs with the dialog busy (see `submit`).
    async fn change_password(self: Rc<Self>, current: Zeroizing<String>, new: Zeroizing<String>) {
        let window = self.window.upgrade();
        let app = window.as_ref().and_then(|window| window.application().and_downcast::<KontofuxApplication>());
        let key = app.as_ref().and_then(|app| app.session().as_ref().map(|session| Arc::clone(&session.key)));
        let (Some(window), Some(app), Some(key)) = (window, app, key) else {
            self.set_busy(false);
            return;
        };
        // A lock meanwhile would drop the new key with the session; it
        // waits the second or so this takes.
        let _unlocked = app.hold_unlocked_briefly();
        let result = gio::spawn_blocking(move || kontofux_core::change_password(&key, &current, &new)).await;
        let new_key = match result {
            Ok(Ok(new_key)) => new_key,
            Err(_) => {
                log::error!("Could not change the password: the key derivation worker panicked");
                self.set_busy(false);
                self.show_error(&gettext("The password could not be changed."), &self.current);
                return;
            }
            Ok(Err(e)) => {
                self.set_busy(false);
                match e {
                    DatabaseError::WrongPassword => {
                        self.show_error(&gettext("The current password is not correct."), &self.current);
                    }
                    e => {
                        log::error!("Could not change the password: {e}");
                        self.show_error(&gettext("The password could not be changed."), &self.current);
                    }
                }
                return;
            }
        };

        let replaced = app.replace_session_key(Arc::new(new_key));
        if !replaced {
            self.set_busy(false);
            self.dialog.close();
            return;
        }
        let saved = app.saver().flush(&app).await;
        self.set_busy(false);
        self.dialog.close();
        if saved {
            window.show_toast(&gettext("Password changed"));
        } else {
            crate::widgets::alert(
                &window,
                &gettext("New Password Not Saved Yet"),
                &gettext(
                    "Your database could not be saved, so it still opens with your old password. Kontofux saves it with the new password as soon as saving works again.",
                ),
            );
        }
    }
}
