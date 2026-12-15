/* main.rs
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

mod account_dialog;
mod accounts;
mod address_book;
mod amount_entry;
mod analysis;
mod application;
mod asked_once;
mod auto_lock;
mod bank_connections;
mod bank_details;
mod bank_facts;
mod bank_progress;
mod bank_prompts;
mod bank_service;
mod bank_setup;
mod bank_sync;
mod budget_dialog;
mod categories;
mod categories_dialog;
mod categorise_dialog;
mod category_picker;
mod change;
mod chart;
mod chart_pan;
mod chart_style;
mod config;
mod context_menu;
mod dates;
mod depot_bank_details;
mod depot_dialogs;
mod depot_edit;
mod depot_overview;
mod depot_payments;
mod depot_rows;
mod detail_row;
mod dev_mode;
#[cfg(test)]
mod display_test;
mod documents;
mod edit_group_dialog;
mod first_screen;
mod flicker;
mod forecast_chart;
mod held_orders;
mod holdings_view;
mod i18n;
mod iban_font;
mod iban_rows;
mod iban_text;
mod import_dialog;
mod lifecycle;
mod logging;
mod order_review;
mod overview;
mod palette;
mod password_dialog;
mod paths;
mod payment_dialog;
mod payment_form;
mod payment_orders_view;
mod plain_text;
mod purpose_text;
mod recipient_picker;
mod recurring_dialog;
mod report_charts;
mod report_text;
mod reports;
mod reports_view;
mod row_columns;
mod row_list;
mod row_model;
mod row_stack;
mod rule_dialog;
mod salary_dialog;
mod saver;
mod scheduled_transfers_view;
mod search_text;
mod search_warmup;
mod secure_text;
mod session;
mod settings_dialog;
mod shortcuts;
mod side_by_side;
mod sidebar_layout;
mod standing_orders_view;
mod statements_view;
mod style;
mod tan_image;
mod transaction_details;
mod transaction_dialog;
mod transaction_rows;
mod transactions;
mod transfer_shortcut;
mod transfers_dialog;
mod undo;
mod unlock_page;
mod widgets;
mod window;
mod window_state;

use self::application::KontofuxApplication;
use self::window::KontofuxWindow;

use config::PKGDATADIR;
use gtk::prelude::*;
use gtk::{gio, glib};

fn main() -> glib::ExitCode {
    // Logging first, so that everything below can report problems.
    logging::init();
    // The app holds the decrypted database, the data key and PINs/TANs
    // while they are typed: a crash must not write them to a core file.
    // (The process stays dumpable: the desktop portals identify the app
    // through /proc/<pid>/root, which a non-dumpable process hides; see
    // docs/threat-model.md.)
    if let Err(e) = kontofux_sandbox::disable_core_dumps() {
        log::warn!("Core dumps stay enabled: {e}");
    }

    // `--dev` must be handled before anything else that touches app data:
    // every other piece of startup (which app-data directory to use, whether
    // to seed demo data, the window title) reads `dev_mode::is_dev_mode()`,
    // which panics if read before `init()` runs.
    //
    // Stripped out of the argument list before `GApplication` ever sees
    // it (via `run_with_args` below instead of plain `run()`) rather than
    // registered as a recognized `GOptionEntry`, since that's a lot of
    // GLib option-parsing ceremony for one boolean switch developers pass
    // by hand.
    let args: Vec<String> = std::env::args().collect();
    let dev = args.iter().any(|arg| arg == "--dev");
    dev_mode::init(dev);
    let args: Vec<String> = args.into_iter().filter(|arg| arg != "--dev").collect();

    // Preferences are plain, small XML, read once here: the language must be
    // known before gettext is set up, and the application caches the rest.
    let (settings, settings_writable) = load_settings(&paths::settings_path());

    // SAFETY: still single-threaded: nothing so far starts a thread (the
    // Rust runtime doesn't, and GTK/GLib aren't initialised yet), and
    // nothing else reads the environment concurrently.
    unsafe { i18n::init(settings.language) };
    i18n::install_translator();

    // Load resources
    let resources =
        gio::Resource::load(PKGDATADIR.to_owned() + "/kontofux.gresource").expect("Could not load resources");
    gio::resources_register(&resources);

    // Create a new GtkApplication. The application manages our main loop,
    // application windows, integration with the window manager/compositor, and
    // desktop features such as file opening and single-instance applications.
    //
    // A distinct application id in dev mode isn't just cosmetic: GApplication
    // uses it for D-Bus-based single-instance activation, so sharing the
    // production id would mean `--dev` sometimes just re-presents an
    // already-running *production* window instead of starting an isolated
    // dev one — silently defeating the whole point of `--dev`. `.Devel` is
    // the same suffix GNOME's own tooling uses for this.
    let app_id = if dev { config::DEVEL_APP_ID } else { config::APP_ID };
    let app = KontofuxApplication::new(app_id, &gio::ApplicationFlags::empty(), settings, settings_writable);

    // Run the application. This function will block until the application
    // exits. Upon return, we have our exit code to return to the shell. (This
    // is the code you see when you do `echo $?` after running a command in a
    // terminal.
    //
    // `run_with_args` (rather than plain `run`, which would just re-read
    // `std::env::args()` including the `--dev` we already stripped above).
    app.run_with_args(&args)
}

/// The preferences to start with, and whether changes may be written. An
/// unreadable file is moved aside (`settings.xml.broken`) before defaults
/// are used, so that saving them later destroys nothing; a file that could
/// not be read at all (a possibly passing I/O error) is never overwritten
/// in this run.
fn load_settings(path: &std::path::Path) -> (kontofux_core::Settings, bool) {
    use kontofux_core::SettingsError;

    let defaults = kontofux_core::Settings::default();
    match kontofux_core::load_or_create_settings(path) {
        Ok(settings) => (settings, true),
        Err(e @ (SettingsError::Parse(_) | SettingsError::TooLarge)) => {
            match kontofux_core::set_aside_broken_settings(path) {
                Ok(broken) => {
                    log::warn!("Settings unreadable ({e}), kept as {} and using defaults", broken.display());
                    (defaults, true)
                }
                Err(set_aside) => {
                    log::warn!("Settings unreadable ({e}) and could not be kept ({set_aside}); using defaults");
                    (defaults, false)
                }
            }
        }
        Err(e) => {
            log::warn!("Failed to read settings ({e}); using defaults and not saving changes this run");
            (defaults, false)
        }
    }
}
