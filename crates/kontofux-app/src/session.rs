/* session.rs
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

// The application's single unlocked-database session. Owned by
// the GNOME app's `KontofuxApplication` (there is one session per running
// app, not per
// window) and populated once the user has unlocked or just created the
// database.

use std::sync::Arc;

pub struct Session {
    /// Shared with a save in flight (see the GNOME app's `saver`); changed only
    /// through `KontofuxApplication::mutate`, which copies it first if a
    /// save still reads it.
    pub database: Arc<kontofux_core::Database>,
    /// The unlocked data key, so changes can be saved without keeping the
    /// password around (it is dropped right after unlocking). Shared with
    /// the saver's worker threads; zeroized when the last reference goes.
    pub key: Arc<kontofux_core::DatabaseKey>,
    /// The database file, locked against other Kontofux processes for as
    /// long as the session (and any save in flight) holds it.
    pub file: Arc<kontofux_core::DatabaseFile>,
}
