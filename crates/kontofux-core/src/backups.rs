/* backups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Where copies of the database are kept apart from `<name>.bak`: the
//! `backups/` directory next to the database file, and the UTC time stamps
//! their names (and the folder of set-aside leftovers) carry.
//!
//! Time stamps are `YYYY-MM-DDTHHMMSSZ`: UTC, so a clock or time-zone
//! change never reorders them, and without colons, so they are valid file
//! names on every system Kontofux may run on.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::Date;

/// The directory of backups next to the database file at `database_path`.
pub(crate) fn dir_beside(database_path: &Path) -> PathBuf {
    database_path.with_file_name("backups")
}

/// `time` as `YYYY-MM-DDTHHMMSSZ` (UTC); a time before 1970 (a badly set
/// clock) as the epoch.
pub(crate) fn utc_stamp(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let of_day = seconds % 86_400;
    format!("{}T{:02}{:02}{:02}Z", Date::from_day_number(days), of_day / 3600, of_day % 3600 / 60, of_day % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stamps_are_utc_without_colons() {
        let at = |seconds: u64| utc_stamp(UNIX_EPOCH + Duration::from_secs(seconds));

        assert_eq!(at(0), "1970-01-01T000000Z");
        // 2026-12-16 09:05:07 UTC.
        assert_eq!(at(1_797_411_907), "2026-12-16T090507Z");
        assert_eq!(at(1_797_465_599), "2026-12-16T235959Z", "the last second of the day");
        assert_eq!(utc_stamp(UNIX_EPOCH - Duration::from_secs(1)), "1970-01-01T000000Z", "before 1970");
    }

    #[test]
    fn the_backups_directory_is_beside_the_database() {
        let path = Path::new("data").join("database.kfxdb");
        assert_eq!(dir_beside(&path), Path::new("data").join("backups"));
    }
}
