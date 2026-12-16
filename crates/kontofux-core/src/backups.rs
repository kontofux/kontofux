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

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::fs_atomic::{self, Placed};
use crate::Date;

/// Why a backup was made; the end of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// The database file before a save that changed its key block (a new
    /// password): opens with the password from before.
    BeforePasswordChange,
    /// A damaged database file a restore replaced.
    SetAside,
}

impl Reason {
    fn name(self) -> &'static str {
        match self {
            Reason::BeforePasswordChange => "before-password-change",
            Reason::SetAside => "set-aside",
        }
    }
}

/// Most backups of one reason made in the same second (`-2` … `-9`).
const MAX_SAME_SECOND: u32 = 9;

/// The directory of backups next to the database file at `database_path`.
pub(crate) fn dir_beside(database_path: &Path) -> PathBuf {
    database_path.with_file_name("backups")
}

/// The name of a backup made at `time` for `reason`, the `n`th of them in
/// that second: `<stamp>-<reason>.kfxdb`, from the second on
/// `<stamp>-<reason>-<n>.kfxdb`.
fn file_name(time: SystemTime, reason: Reason, n: u32) -> String {
    match n {
        1 => format!("{}-{}.kfxdb", utc_stamp(time), reason.name()),
        n => format!("{}-{}-{n}.kfxdb", utc_stamp(time), reason.name()),
    }
}

/// Keeps the database file at `database_path` as a backup made at `now`
/// for `reason`, in [`dir_beside`] it (created owner-only): a hard link,
/// else a copy (see [`fs_atomic::link_or_copy`]); never replacing another
/// backup. Returns where it is.
pub(crate) fn keep(database_path: &Path, now: SystemTime, reason: Reason) -> io::Result<PathBuf> {
    let dir = dir_beside(database_path);
    for n in 1..=MAX_SAME_SECOND {
        let target = dir.join(file_name(now, reason, n));
        match fs_atomic::link_or_copy(database_path, &target) {
            Ok(Placed::Linked | Placed::Copied) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// The time of the oldest content any backup of the database at
/// `database_path` holds: the earliest modification time of `.bak`,
/// `.v<N>.bak`, `.damaged[-<n>]` and of every file in `backups/` (the time
/// of a backup's content: links share it, copies are given it). `None`
/// without backups; the epoch if a backup's time can't be read, so that
/// nothing a backup may need is taken for unneeded. A symlink of such a
/// name counts with the time of what it points to (a dangling one not).
pub(crate) fn oldest_content_time(database_path: &Path) -> io::Result<Option<SystemTime>> {
    let file_name = database_path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let beside = regular_files(database_path.parent().unwrap_or(Path::new("")), |name| {
        crate::leftovers::is_copy_beside(file_name, name)
    })?;
    let in_backups = regular_files(&dir_beside(database_path), |name| !is_temp_file(name))?;
    Ok(beside.into_iter().chain(in_backups).map(|modified| modified.unwrap_or(UNIX_EPOCH)).min())
}

/// The modification times of the files in `dir` whose names `wanted`
/// accepts, symlinks to files with their target's (none if `dir` doesn't
/// exist).
fn regular_files(dir: &Path, wanted: impl Fn(&str) -> bool) -> io::Result<Vec<Option<SystemTime>>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut times = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(&wanted) {
            continue;
        }
        // The entry itself, then a symlink's target (only read).
        let mut metadata = entry.metadata()?;
        if metadata.file_type().is_symlink() {
            metadata = match std::fs::metadata(entry.path()) {
                Ok(target) => target,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                // Unknown: counts as the oldest.
                Err(_) => {
                    times.push(None);
                    continue;
                }
            };
        }
        if metadata.file_type().is_file() {
            times.push(metadata.modified().ok());
        }
    }
    Ok(times)
}

/// Whether `name` is a temp file of a backup being written (see
/// `fs_atomic`): left by a crash, removed under the database's lock.
pub(crate) fn is_temp_file(name: &str) -> bool {
    name.starts_with('.') && name.contains(".kfxdb.tmp-")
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
    fn backups_of_the_same_second_get_a_number() {
        let dir = crate::test_util::TempDir::new("backups-keep");
        let path = dir.join("db.kfxdb");
        std::fs::write(&path, b"database").unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_797_411_907);

        let kept: Vec<PathBuf> = (0..MAX_SAME_SECOND).map(|_| keep(&path, now, Reason::SetAside).unwrap()).collect();

        assert_eq!(kept[0], dir.join("backups").join("2026-12-16T090507Z-set-aside.kfxdb"));
        assert_eq!(kept[1], dir.join("backups").join("2026-12-16T090507Z-set-aside-2.kfxdb"));
        assert_eq!(kept[8], dir.join("backups").join("2026-12-16T090507Z-set-aside-9.kfxdb"));
        assert_eq!(keep(&path, now, Reason::SetAside).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let other = keep(&path, now, Reason::BeforePasswordChange).unwrap();
        assert_eq!(other.file_name().unwrap(), "2026-12-16T090507Z-before-password-change.kfxdb");
        for kept in kept {
            assert_eq!(std::fs::read(kept).unwrap(), b"database");
        }
        assert!(is_temp_file(".2026-12-16T090507Z-set-aside.kfxdb.tmp-1-ab"));
        assert!(!is_temp_file("2026-12-16T090507Z-set-aside.kfxdb"));
    }

    #[test]
    fn the_oldest_backup_is_the_earliest_content_of_any_kind() {
        use std::fs::{self, File};

        let dir = crate::test_util::TempDir::new("backups-oldest");
        let path = dir.join("db.kfxdb");
        let day = |n: u64| UNIX_EPOCH + Duration::from_secs(n * 86_400);
        let write = |name: &str, modified: SystemTime| {
            let file = dir.join(name);
            fs::write(&file, b"x").unwrap();
            File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
        };
        assert_eq!(oldest_content_time(&path).unwrap(), None, "no backups");
        write("db.kfxdb", day(1));
        write("settings.xml", day(2));
        assert_eq!(oldest_content_time(&path).unwrap(), None, "the database itself is no backup");

        fs::create_dir(dir.join("backups")).unwrap();
        write("backups/2026-12-01T000000Z-daily.kfxdb", day(50));
        write("backups/.2026-12-02T000000Z-daily.kfxdb.tmp-1-ab", day(3));
        assert_eq!(oldest_content_time(&path).unwrap(), Some(day(50)), "temp files are no backups");
        write("db.kfxdb.bak", day(40));
        assert_eq!(oldest_content_time(&path).unwrap(), Some(day(40)));
        write("db.kfxdb.damaged-2", day(30));
        assert_eq!(oldest_content_time(&path).unwrap(), Some(day(30)));
        write("db.kfxdb.v1.bak", day(20));
        assert_eq!(oldest_content_time(&path).unwrap(), Some(day(20)));
        write("backups/unknown file", day(10));
        assert_eq!(oldest_content_time(&path).unwrap(), Some(day(10)), "whatever is in backups/");
    }

    /// A symlinked backup (into a sync folder) counts with the time of
    /// what it points to; a dangling one is nothing.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_backup_counts_with_its_targets_time() {
        use std::fs::{self, File};

        let dir = crate::test_util::TempDir::new("backups-oldest-symlink");
        let path = dir.join("db.kfxdb");
        let target = dir.join("elsewhere");
        fs::write(&target, b"x").unwrap();
        let day_5 = UNIX_EPOCH + Duration::from_secs(5 * 86_400);
        File::options().write(true).open(&target).unwrap().set_modified(day_5).unwrap();
        std::os::unix::fs::symlink(dir.join("absent"), dir.join("db.kfxdb.v1.bak")).unwrap();
        assert_eq!(oldest_content_time(&path).unwrap(), None, "dangling");

        std::os::unix::fs::symlink(&target, dir.join("db.kfxdb.bak")).unwrap();

        assert_eq!(oldest_content_time(&path).unwrap(), Some(day_5));
    }

    #[test]
    fn the_backups_directory_is_beside_the_database() {
        let path = Path::new("data").join("database.kfxdb");
        assert_eq!(dir_beside(&path), Path::new("data").join("backups"));
    }
}
