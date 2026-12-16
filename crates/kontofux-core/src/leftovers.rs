/* leftovers.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What an earlier database left next to a database file that is missing:
//! its backups and documents. A new database must not be created over them
//! (its first save would rotate the new file over the old `.bak`, and the
//! collection of unreferenced attachments would delete every document), so
//! the app first finds them ([`find`]) and, if the user chooses to start
//! over, moves them into a folder of their own ([`set_aside`]): renamed in
//! the same directory, nothing copied, nothing deleted.
//!
//! Only regular files and real directories count; a symlink of a
//! leftover's name is neither counted nor moved (nor followed).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::{backups, fs_atomic};

/// The leftovers of an earlier database next to a database file (counts
/// only: nothing is opened or decrypted).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// `<name>.bak`, the previous generation of the database.
    pub backup: bool,
    /// `<name>.v<N>.bak`: originals of databases converted to a newer
    /// format.
    pub migration_originals: usize,
    /// `<name>.damaged`, `<name>.damaged-<n>`: damaged files a restore set
    /// aside.
    pub damaged: usize,
    /// Entries in `backups/`.
    pub backups: usize,
    /// Entries in `attachments/` (the encrypted documents).
    pub attachments: usize,
}

impl Leftovers {
    /// Whether nothing was left.
    pub fn is_empty(&self) -> bool {
        *self == Leftovers::default()
    }

    /// Whether a new database must not be created next to them: its saves
    /// would replace or mix with backups of the earlier one.
    pub fn block_creating(&self) -> bool {
        self.backup || self.backups > 0
    }
}

/// What kind of leftover a name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Backup,
    MigrationOriginal,
    Damaged,
    BackupsDir,
    AttachmentsDir,
}

/// The leftovers next to `database_path` (none if its directory doesn't
/// exist).
pub(crate) fn find(database_path: &Path) -> io::Result<Leftovers> {
    let mut found = Leftovers::default();
    for (_, kind, entries) in scan(database_path)? {
        match kind {
            Kind::Backup => found.backup = true,
            Kind::MigrationOriginal => found.migration_originals += 1,
            Kind::Damaged => found.damaged += 1,
            Kind::BackupsDir => found.backups = entries,
            Kind::AttachmentsDir => found.attachments = entries,
        }
    }
    Ok(found)
}

/// Moves every leftover next to `database_path` into the folder
/// `orphaned-<UTC time of now>` in the same directory (created owner-only,
/// or reused if a partial earlier attempt with the same `now` made it), by
/// renaming: never copying, deleting or replacing anything. Returns the
/// folder, `None` if there was nothing to move. The caller holds the
/// database's lock and checked that the database file doesn't exist.
///
/// On an error, what was moved stays moved: calling this again with the
/// same `now` moves the rest into the same folder.
pub(crate) fn set_aside(database_path: &Path, now: SystemTime) -> io::Result<Option<PathBuf>> {
    let found = scan(database_path)?;
    if found.is_empty() {
        return Ok(None);
    }
    let dir = database_path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let folder = dir.join(folder_name(now));
    fs_atomic::create_private_dir(&folder)?;
    for (name, _, _) in found {
        fs_atomic::rename_new(&dir.join(&name), &folder.join(&name))?;
    }
    fs_atomic::sync_dir(&folder)?;
    fs_atomic::sync_dir(dir)?;
    Ok(Some(folder))
}

/// The name of the folder [`set_aside`] moves leftovers into at `now`.
pub fn folder_name(now: SystemTime) -> String {
    format!("orphaned-{}", backups::utc_stamp(now))
}

/// The leftovers' names, kinds and (for directories) entry counts.
fn scan(database_path: &Path) -> io::Result<Vec<(OsString, Kind, usize)>> {
    let (Some(dir), Some(file_name)) = (database_path.parent(), database_path.file_name().and_then(|n| n.to_str()))
    else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let backups_dir = backups::dir_beside(database_path);
    let backups_name = backups_dir.file_name().unwrap_or_default();
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        // The entry's own type: a symlink is never followed.
        let file_type = entry.file_type()?;
        let kind = if file_type.is_file() {
            name.to_str().and_then(|name| file_kind(file_name, name))
        } else if file_type.is_dir() {
            if name == backups_name {
                Some(Kind::BackupsDir)
            } else if name == "attachments" {
                Some(Kind::AttachmentsDir)
            } else {
                None
            }
        } else {
            None
        };
        let Some(kind) = kind else { continue };
        let entries = match kind {
            Kind::BackupsDir | Kind::AttachmentsDir => fs::read_dir(entry.path())?.count(),
            _ => 1,
        };
        if entries > 0 {
            found.push((name, kind, entries));
        }
    }
    Ok(found)
}

/// Whether the regular file `name` next to the database `file_name` is a
/// copy of it: `.bak`, `.v<N>.bak` or `.damaged[-<n>]`.
pub(crate) fn is_copy_beside(file_name: &str, name: &str) -> bool {
    file_kind(file_name, name).is_some()
}

/// The kind of the regular file `name` next to the database `file_name`.
fn file_kind(file_name: &str, name: &str) -> Option<Kind> {
    let suffix = name.strip_prefix(file_name)?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if suffix == ".bak" {
        Some(Kind::Backup)
    } else if suffix.strip_prefix(".v").and_then(|rest| rest.strip_suffix(".bak")).is_some_and(is_number) {
        Some(Kind::MigrationOriginal)
    } else if suffix == ".damaged" || suffix.strip_prefix(".damaged-").is_some_and(is_number) {
        Some(Kind::Damaged)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;
    use std::time::{Duration, UNIX_EPOCH};

    const NOW: Duration = Duration::from_secs(1_797_411_907);

    fn now() -> SystemTime {
        UNIX_EPOCH + NOW
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// Every kind of leftover once, plus what is no leftover.
    fn leave_everything(dir: &TempDir) {
        for name in ["db.kfxdb.bak", "db.kfxdb.v1.bak", "db.kfxdb.v2.bak", "db.kfxdb.damaged", "db.kfxdb.damaged-2"] {
            fs::write(dir.join(name), name).unwrap();
        }
        fs::create_dir(dir.join("backups")).unwrap();
        fs::write(dir.join("backups").join("2026-12-01T000000Z-daily.kfxdb"), b"old").unwrap();
        fs::create_dir(dir.join("attachments")).unwrap();
        for blob in ["a.kfxblob", "b.kfxblob"] {
            fs::write(dir.join("attachments").join(blob), b"blob").unwrap();
        }
        for name in [
            "db.kfxdb.lock",
            "settings.xml",
            ".db.kfxdb.tmp-1-ab",
            "db.kfxdb.vx.bak",
            "db.kfxdb.damaged-",
            "other.kfxdb.bak",
        ] {
            fs::write(dir.join(name), b"not a leftover").unwrap();
        }
    }

    #[test]
    fn every_kind_of_leftover_is_found() {
        let dir = TempDir::new("leftovers-find");
        leave_everything(&dir);

        let found = find(&dir.join("db.kfxdb")).unwrap();

        assert_eq!(found, Leftovers { backup: true, migration_originals: 2, damaged: 2, backups: 1, attachments: 2 });
        assert!(found.block_creating());
    }

    #[test]
    fn nothing_and_empty_directories_are_no_leftovers() {
        let dir = TempDir::new("leftovers-none");
        assert!(find(&dir.join("absent").join("db.kfxdb")).unwrap().is_empty(), "no directory");
        fs::create_dir(dir.join("backups")).unwrap();
        fs::create_dir(dir.join("attachments")).unwrap();
        fs::write(dir.join("settings.xml"), b"settings").unwrap();

        assert!(find(&dir.join("db.kfxdb")).unwrap().is_empty());
    }

    #[test]
    fn only_backups_block_creating() {
        let documents = Leftovers { attachments: 3, damaged: 1, migration_originals: 1, ..Leftovers::default() };
        assert!(!documents.block_creating());
        assert!(Leftovers { backups: 1, ..documents }.block_creating());
        assert!(Leftovers { backup: true, ..documents }.block_creating());
    }

    #[test]
    fn setting_aside_moves_exactly_the_leftovers_into_one_folder() {
        let dir = TempDir::new("leftovers-set-aside");
        leave_everything(&dir);
        let before = names(dir.path());

        let folder = set_aside(&dir.join("db.kfxdb"), now()).unwrap();

        let folder = folder.expect("something was moved");
        assert_eq!(folder, dir.join("orphaned-2026-12-16T090507Z"));
        let moved = [
            "attachments",
            "backups",
            "db.kfxdb.bak",
            "db.kfxdb.damaged",
            "db.kfxdb.damaged-2",
            "db.kfxdb.v1.bak",
            "db.kfxdb.v2.bak",
        ];
        assert_eq!(names(&folder), moved);
        let mut left: Vec<String> = before.into_iter().filter(|name| !moved.contains(&name.as_str())).collect();
        left.push("orphaned-2026-12-16T090507Z".into());
        left.sort();
        assert_eq!(names(dir.path()), left);
        assert_eq!(fs::read(folder.join("db.kfxdb.bak")).unwrap(), b"db.kfxdb.bak", "renamed, not rewritten");
        assert_eq!(names(&folder.join("attachments")), ["a.kfxblob", "b.kfxblob"]);
        assert!(find(&dir.join("db.kfxdb")).unwrap().is_empty());
        assert_eq!(set_aside(&dir.join("db.kfxdb"), now()).unwrap(), None, "nothing left to move");
    }

    #[test]
    fn a_repeated_attempt_moves_the_rest_into_the_same_folder() {
        let dir = TempDir::new("leftovers-again");
        leave_everything(&dir);
        let folder = dir.path().join(folder_name(now()));
        // What an attempt that failed after the first rename left.
        fs::create_dir(&folder).unwrap();
        fs::rename(dir.join("db.kfxdb.bak"), folder.join("db.kfxdb.bak")).unwrap();

        assert_eq!(set_aside(&dir.join("db.kfxdb"), now()).unwrap(), Some(folder.clone()));

        assert_eq!(names(&folder).len(), 7);
    }

    #[test]
    fn setting_aside_never_replaces_what_is_in_the_folder() {
        let dir = TempDir::new("leftovers-no-clobber");
        fs::write(dir.join("db.kfxdb.bak"), b"the leftover").unwrap();
        let folder = dir.path().join(folder_name(now()));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("db.kfxdb.bak"), b"already there").unwrap();

        let error = set_aside(&dir.join("db.kfxdb"), now()).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(folder.join("db.kfxdb.bak")).unwrap(), b"already there");
        assert_eq!(fs::read(dir.join("db.kfxdb.bak")).unwrap(), b"the leftover");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_neither_counted_nor_moved_nor_followed() {
        let dir = TempDir::new("leftovers-symlinks");
        let elsewhere = TempDir::new("leftovers-symlink-targets");
        fs::write(elsewhere.join("file"), b"not ours").unwrap();
        fs::create_dir(elsewhere.join("dir")).unwrap();
        fs::write(elsewhere.join("dir").join("blob"), b"not ours").unwrap();
        std::os::unix::fs::symlink(elsewhere.join("file"), dir.join("db.kfxdb.bak")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("dir"), dir.join("attachments")).unwrap();
        fs::write(dir.join("db.kfxdb.damaged"), b"damaged").unwrap();

        assert_eq!(find(&dir.join("db.kfxdb")).unwrap(), Leftovers { damaged: 1, ..Leftovers::default() });
        let folder = set_aside(&dir.join("db.kfxdb"), now()).unwrap().unwrap();

        assert_eq!(names(&folder), ["db.kfxdb.damaged"]);
        assert!(fs::symlink_metadata(dir.join("db.kfxdb.bak")).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(dir.join("attachments")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(elsewhere.join("file")).unwrap(), b"not ours");
        assert_eq!(names(&elsewhere.join("dir")), ["blob"]);
    }
}
