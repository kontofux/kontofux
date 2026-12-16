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

// Locking the database without the user asking (see
// `KontofuxApplication::request_lock`):
//
//   - after the inactivity the user configured (`Settings::auto_lock`):
//     any input event in a Kontofux window counts as activity, and a
//     timer checks a few times a minute whether the time is up;
//   - when the screen locks: GTK reports it as
//     `GtkApplication:screensaver-active` (through the session manager, or
//     the desktop portal in a sandbox);
//   - when the computer is about to suspend: logind's `PrepareForSleep`
//     signal on the system bus. Kontofux takes no delay inhibitor, so the
//     lock usually, but not certainly, happens before the system sleeps;
//     desktops that lock the screen on suspend also trigger the screen
//     lock case. In a sandbox without access to logind this signal never
//     arrives.
//
// A lock never interrupts bank activity or drops unsaved changes; it waits
// or is skipped instead (see `kontofux_app::lifecycle`).

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gio, glib};

use crate::application::{KontofuxApplication, LockTrigger};

/// How often the inactivity timer looks at the clock.
const CHECK_INTERVAL_SECONDS: u32 = 15;

/// Whether `timeout` (none: never) has passed since `last_activity`.
pub(crate) fn idle_expired(last_activity: Instant, now: Instant, timeout: Option<Duration>) -> bool {
    timeout.is_some_and(|timeout| now.saturating_duration_since(last_activity) >= timeout)
}

/// Tracks the user's last activity while the database is unlocked.
pub(crate) struct IdleMonitor {
    last_activity: Cell<Instant>,
    timer: RefCell<Option<glib::SourceId>>,
}

impl Default for IdleMonitor {
    fn default() -> Self {
        IdleMonitor { last_activity: Cell::new(Instant::now()), timer: RefCell::default() }
    }
}

impl IdleMonitor {
    pub(crate) fn note_activity(&self) {
        self.last_activity.set(Instant::now());
    }

    /// Starts watching for inactivity (the database was just unlocked).
    pub(crate) fn start(&self, app: &KontofuxApplication) {
        self.stop();
        self.note_activity();
        let app = app.downgrade();
        let timer = glib::timeout_add_seconds_local(CHECK_INTERVAL_SECONDS, move || {
            let Some(app) = app.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let timeout = app.settings().auto_lock.timeout();
            if idle_expired(app.imp().idle.last_activity.get(), Instant::now(), timeout) {
                app.request_lock(LockTrigger::Inactivity);
            }
            glib::ControlFlow::Continue
        });
        self.timer.replace(Some(timer));
    }

    /// Stops watching (the database locked, or the app quits).
    pub(crate) fn stop(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }
}

/// Counts every input event that reaches `window` as activity.
pub(crate) fn watch_activity(window: &impl IsA<gtk::Widget>, app: &KontofuxApplication) {
    let controller = gtk::EventControllerLegacy::new();
    controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let app = app.downgrade();
    controller.connect_event(move |_, _| {
        if let Some(app) = app.upgrade() {
            app.note_activity();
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
            app.request_lock(LockTrigger::ScreenLocked);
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
                    app.request_lock(LockTrigger::Suspend);
                }
            },
        );
        app.imp().sleep_watch.replace(Some(SleepWatch { connection, subscription: Some(subscription) }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inactivity_timeout_expires_only_once_it_has_fully_passed() {
        let start = Instant::now();
        let fifteen = Some(Duration::from_secs(15 * 60));

        assert!(!idle_expired(start, start + Duration::from_secs(14 * 60), fifteen));
        assert!(idle_expired(start, start + Duration::from_secs(15 * 60), fifteen));
        assert!(!idle_expired(start, start + Duration::from_secs(24 * 3600), None), "never");
        assert!(!idle_expired(start + Duration::from_secs(5), start, fifteen), "a clock that went back");
    }
}
