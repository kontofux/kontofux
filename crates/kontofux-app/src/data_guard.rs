/* data_guard.rs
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

// Whether this build may open the user's database. A build whose database
// format isn't released yet would convert it to a format that no released
// Kontofux reads, and that may still change: such a build opens only the
// demo data of `--dev`, which has a directory of its own (see `dev_mode`).
// `App` asks before it touches a database file: to unlock, create or
// restore one, or to move what an earlier one left aside.
//
// Decided by the build and the command line alone: no setting, environment
// variable or file changes it.

use crate::i18n::gettext;

/// This build doesn't open the user's data: its database format isn't
/// released yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnfinishedVersion;

impl UnfinishedVersion {
    /// Why, and what to do, for the user.
    pub(crate) fn text() -> String {
        gettext(
            "This is an unfinished development version of Kontofux. It doesn’t open your data. Start it with “--dev” to try it with demo data.",
        )
    }
}

/// Whether a build may open a database: any database once its format is
/// released, only the demo data before.
fn decide(schema_released: bool, dev_mode: bool) -> Result<(), UnfinishedVersion> {
    if schema_released || dev_mode {
        Ok(())
    } else {
        Err(UnfinishedVersion)
    }
}

/// [`decide`] for this build and this run.
pub(crate) fn check() -> Result<(), UnfinishedVersion> {
    decide(kontofux_core::CURRENT_SCHEMA_RELEASED, crate::dev_mode::is_dev_mode())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checked here for every case: tests always run in dev mode, where
    /// `check` never refuses.
    #[test]
    fn an_unreleased_format_opens_only_demo_data() {
        assert_eq!(decide(false, false), Err(UnfinishedVersion), "the user's data");
        assert_eq!(decide(false, true), Ok(()), "demo data");
        assert_eq!(decide(true, false), Ok(()), "a released format");
        assert_eq!(decide(true, true), Ok(()));
    }

    #[test]
    fn tests_open_their_databases() {
        assert_eq!(check(), Ok(()));
    }
}
