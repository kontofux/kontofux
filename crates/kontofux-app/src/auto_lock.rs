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

// When the database locks for inactivity (see the GNOME app's
// `auto_lock`, which watches for it).

use std::time::{Duration, Instant};

/// Whether `timeout` (none: never) has passed since `last_activity`.
pub fn idle_expired(last_activity: Instant, now: Instant, timeout: Option<Duration>) -> bool {
    timeout.is_some_and(|timeout| now.saturating_duration_since(last_activity) >= timeout)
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
