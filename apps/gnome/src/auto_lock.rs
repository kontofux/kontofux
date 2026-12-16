/* auto_lock.rs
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

// What tells the application to lock the database without the user asking
// (`kontofux_app::application::App::request_lock`; it decides, and checks
// for inactivity itself, `kontofux_app::auto_lock`):
//
//   - activity: any input event in a Kontofux window counts
//     (`App::note_activity`);
//   - the screen locks: GTK reports it as
//     `GtkApplication:screensaver-active` (through the session manager, or
//     the desktop portal in a sandbox);
//   - the computer is about to suspend: logind's `PrepareForSleep`
//     signal on the system bus. Kontofux takes no delay inhibitor, so the
//     lock usually, but not certainly, happens before the system sleeps;
//     desktops that lock the screen on suspend also trigger the screen
//     lock case. In a sandbox without access to logind this signal never
//     arrives.

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gio, glib};

use crate::application::{KontofuxApplication, LockTrigger};

/// Counts every input event that reaches `window` as activity.
pub(crate) fn watch_activity(window: &impl IsA<gtk::Widget>, app: &KontofuxApplication) {
    let controller = gtk::EventControllerLegacy::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let app = app.downgrade();
    controller.connect_event(move |_, _| {
        if let Some(app) = app.upgrade() {
            app.core().note_activity();
        }
        glib::Propagation::Proceed
    });
    window.add_controller(controller);
}

/// The subscription to logind's `PrepareForSleep`; unsubscribed when
/// dropped.
pub(crate) struct SleepWatch {
    connection: gio::DBusConnection,
    subscription: Option<gio::SignalSubscriptionId>,
}

impl Drop for SleepWatch {
    fn drop(&mut self) {
        if let Some(subscription) = self.subscription.take() {
            self.connection.signal_unsubscribe(subscription);
        }
    }
}

/// Locks when the screen locks or the computer is about to suspend (see
/// the module documentation). Call once, at startup.
pub(crate) fn watch_session(app: &KontofuxApplication) {
    app.connect_screensaver_active_notify(|app| {
        if app.is_screensaver_active() {
            app.core().request_lock(LockTrigger::ScreenLocked);
        }
    });

    let weak = app.downgrade();
    glib::spawn_future_local(async move {
        let connection = match gio::bus_get_future(gio::BusType::System).await {
            Ok(connection) => connection,
            Err(e) => {
                log::info!("No system bus, so no lock before suspend: {e}");
                return;
            }
        };
        let Some(app) = weak.upgrade() else {
            return;
        };
        let target = app.downgrade();
        let subscription = connection.signal_subscribe(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, parameters| {
                let going_to_sleep = parameters.get::<(bool,)>().is_some_and(|(start,)| start);
                if let (true, Some(app)) = (going_to_sleep, target.upgrade()) {
                    app.core().request_lock(LockTrigger::Suspend);
                }
            },
        );
        app.imp().sleep_watch.replace(Some(SleepWatch { connection, subscription: Some(subscription) }));
    });
}
