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

// Locking the database after the inactivity the user configured
// (`Settings::auto_lock`): the shell reports the user's activity
// (`App::note_activity`; the GNOME app: any input event in its windows),
// and a timer checks a few times a minute whether the time is up. Locking
// when the screen locks or the computer suspends is the shell's to notice
// (`App::request_lock`). A lock never interrupts bank activity or drops
// unsaved changes; it waits or is skipped instead (see `lifecycle`).

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::application::App;
use crate::host::TimerId;
use crate::lifecycle::LockTrigger;

/// How often the inactivity timer looks at the clock.
const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Whether `timeout` (none: never) has passed since `last_activity`.
pub fn idle_expired(last_activity: Instant, now: Instant, timeout: Option<Duration>) -> bool {
    timeout.is_some_and(|timeout| now.saturating_duration_since(last_activity) >= timeout)
}

/// Tracks the user's last activity while the database is unlocked.
pub(crate) struct IdleMonitor {
    last_activity: Cell<Instant>,
    timer: Cell<Option<TimerId>>,
}

impl IdleMonitor {
    pub(crate) fn new(now: Instant) -> Self {
        IdleMonitor { last_activity: Cell::new(now), timer: Cell::new(None) }
    }

    pub(crate) fn note_activity(&self, now: Instant) {
        self.last_activity.set(now);
    }

    /// Starts watching for inactivity (the database was just unlocked).
    pub(crate) fn start(&self, app: &App) {
        self.stop(app);
        self.note_activity(app.host().now());
        self.check_later(app);
    }

    /// Stops watching (the database locked, or the app quits).
    pub(crate) fn stop(&self, app: &App) {
        if let Some(timer) = self.timer.take() {
            app.host().cancel(timer);
        }
    }

    fn check_later(&self, app: &App) {
        let weak = app.downgrade();
        let timer = app.host().call_later(
            CHECK_INTERVAL,
            Box::new(move || {
                if let Some(app) = weak.upgrade() {
                    app.idle_monitor().check(&app);
                }
            }),
        );
        self.timer.set(Some(timer));
    }

    fn check(&self, app: &App) {
        // The next check first: locking now stops it.
        self.check_later(app);
        let timeout = app.settings().auto_lock.timeout();
        if idle_expired(self.last_activity.get(), app.host().now(), timeout) {
            app.request_lock(LockTrigger::Inactivity);
        }
    }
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
