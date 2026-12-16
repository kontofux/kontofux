/* save_copy.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Save a Copy…" in the GNOME app: what the copy holds is said first, then
// the file chooser (through the file portal in the Flatpak, which grants
// exactly the chosen file) and `App::save_copy`. What is said is
// `kontofux_app::save_copy`.

use adw::prelude::*;
use gtk::glib;

use kontofux_app::save_copy::{copy_file_name, copy_saved_message, save_copy_question, save_copy_title, SaveCopyError};

use crate::window::KontofuxWindow;

/// Asks, then lets the user choose where the copy of the database goes.
pub(crate) fn present(window: &KontofuxWindow) {
    let weak = window.downgrade();
    crate::widgets::ask(window, &save_copy_question(), move || {
        if let Some(window) = weak.upgrade() {
            glib::spawn_future_local(choose_and_save(window));
        }
    });
}

async fn choose_and_save(window: KontofuxWindow) {
    let dialog = gtk::FileDialog::builder()
        .title(save_copy_title())
        .initial_name(copy_file_name(kontofux_app::dates::today()))
        .modal(true)
        .build();
    // Cancelled, or the chooser failed (it says so itself).
    let Ok(file) = dialog.save_future(Some(&window)).await else { return };
    let saved = match file.path() {
        Some(path) => window.app().core().save_copy(path).await,
        None => Err(SaveCopyError::NotLocal),
    };
    match saved {
        Ok(()) => window.show_toast(&copy_saved_message().body),
        Err(error) => window.show_toast(&error.message().body),
    }
}
