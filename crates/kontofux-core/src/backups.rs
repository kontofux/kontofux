/* backups.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The copies of the database kept apart from the file itself: the
//! `backups/` directory next to it, with a UTC time and the reason in each
//! name (`<time>-<reason>.kfxdb`), and the older copies next to the file
//! (`<name>.bak`, `<name>.v<N>.bak`, `<name>.damaged[-<n>]`). Naming,
//! listing, retention and deletion.
//!
//! Time stamps are `YYYY-MM-DDTHHMMSSZ`: UTC, so a clock or time-zone
//! change never reorders them, and without colons, so they are valid file
//! names on every system Kontofux may run on.
//!
//! A backup is a complete database file in the unchanged envelope: it
//! carries its own key block, so it opens with the password it was made
//! with, and older Kontofux versions can open it. Every backup's
//! modification time is the time of its content (links share the file's,
//! copies are given it, written snapshots get the time they were taken),
//! which the collection of unused documents relies on (`attachments`).
//!
//! The user interface never passes paths: a [`BackupId`] made by
//! [`list`] is the only handle, and it names a file in `backups/` or one
//! of the copies next to the database, never anything else.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fs_atomic::{self, Placed};
use crate::leftovers::{self, Kind};
use crate::Date;

/// Why a backup was made; the end of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackupReason {
    /// The automatic backup at the first save of a day (or of the
    /// interval set): the file as it was before that save.
    Daily,
    /// The user asked for it ("Back Up Now").
    Manual,
    BeforeImport,
    BeforeAccountDeletion,
    BeforeCategoryDeletion,
    BeforeStatementDeletion,
    /// Before an account switched to another bank connection (one source
    /// per account).
    BeforeSourceSwitch,
    /// The file before a save that changed its key block (a new password):
    /// opens with the password from before.
    BeforePasswordChange,
    /// The database a restore replaced, as the session that had it open
    /// last saved it.
    BeforeRestore,
    /// A database file a restore replaced that no session had open (it is
    /// damaged, or a newer version wrote it): kept for good.
    SetAside,
    /// A database file another program put in place, which a save
    /// replaced.
    Replaced,
}

impl BackupReason {
    /// Every reason, for parsing.
    const ALL: [BackupReason; 11] = [
        BackupReason::Daily,
        BackupReason::Manual,
        BackupReason::BeforeImport,
        BackupReason::BeforeAccountDeletion,
        BackupReason::BeforeCategoryDeletion,
        BackupReason::BeforeStatementDeletion,
        BackupReason::BeforeSourceSwitch,
        BackupReason::BeforePasswordChange,
        BackupReason::BeforeRestore,
        BackupReason::SetAside,
        BackupReason::Replaced,
    ];

    fn name(self) -> &'static str {
        match self {
            BackupReason::Daily => "daily",
            BackupReason::Manual => "manual",
            BackupReason::BeforeImport => "before-import",
            BackupReason::BeforeAccountDeletion => "before-account-deletion",
            BackupReason::BeforeCategoryDeletion => "before-category-deletion",
            BackupReason::BeforeStatementDeletion => "before-statement-deletion",
            BackupReason::BeforeSourceSwitch => "before-source-switch",
            BackupReason::BeforePasswordChange => "before-password-change",
            BackupReason::BeforeRestore => "before-restore",
            BackupReason::SetAside => "set-aside",
            BackupReason::Replaced => "replaced",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.name() == name)
    }

    /// Which backups it is pruned with.
    pub fn class(self) -> BackupClass {
        match self {
            BackupReason::Daily => BackupClass::Automatic,
            BackupReason::BeforeImport
            | BackupReason::BeforeAccountDeletion
            | BackupReason::BeforeCategoryDeletion
            | BackupReason::BeforeStatementDeletion
            | BackupReason::BeforeSourceSwitch
            | BackupReason::BeforePasswordChange
            | BackupReason::BeforeRestore => BackupClass::BeforeChange,
            BackupReason::Manual | BackupReason::SetAside | BackupReason::Replaced => BackupClass::Kept,
        }
    }
}

/// Backups that are pruned together: once a new one is made, the oldest
/// beyond those kept are deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackupClass {
    /// The automatic ones: the newest as many as the setting says stay.
    Automatic,
    /// Those made before a risky change: the newest
    /// [`KEEP_BEFORE_CHANGE`] stay.
    BeforeChange,
    /// Never deleted automatically (the user's own, set-aside and replaced
    /// files).
    Kept,
}

/// How many backups made before a risky change are kept.
pub const KEEP_BEFORE_CHANGE: usize = 5;

/// What a listed backup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackupKind {
    /// In `backups/`, made for this reason.
    Made(BackupReason),
    /// `<name>.bak`: the version the last session started from.
    Previous,
    /// `<name>.v<N>.bak`: the original of a database converted from the
    /// older schema `N`.
    Original { schema: u32 },
    /// `<name>.damaged[-<n>]`: a damaged file a restore set aside (before
    /// 0.0.6).
    Damaged,
    /// A file in `backups/` whose name Kontofux doesn't know: listed, never
    /// deleted automatically.
    Unknown,
}

impl BackupKind {
    /// Which backups it is pruned with.
    pub fn class(self) -> BackupClass {
        match self {
            BackupKind::Made(reason) => reason.class(),
            _ => BackupClass::Kept,
        }
    }
}

/// Names one backup of the database (made by [`crate::list_backups`]): a file in
/// `backups/` or a copy next to the database file. The only handle the
/// user interface passes back, so it can't name anything else.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BackupId {
    in_backups: bool,
    name: String,
}

impl BackupId {
    /// The backup named `name` in `backups/`.
    pub(crate) fn in_backups(name: String) -> Self {
        BackupId { in_backups: true, name }
    }

    /// A backup of that name in `backups/`, for the tests of the crates
    /// that show backups (the core's list makes them otherwise).
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(name: &str) -> Self {
        BackupId { in_backups: true, name: name.to_owned() }
    }

    /// The file's name (in `backups/`, or next to the database).
    pub fn file_name(&self) -> &str {
        &self.name
    }

    /// Where the backup of the database at `database_path` is; refuses a
    /// name that is not one plain file name of a backup.
    pub(crate) fn path(&self, database_path: &Path) -> io::Result<PathBuf> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "not the name of a backup");
        let plain = Path::new(&self.name).file_name().is_some_and(|name| name == self.name.as_str())
            && !self.name.starts_with('.');
        if !plain {
            return Err(invalid());
        }
        if self.in_backups {
            return Ok(dir_beside(database_path).join(&self.name));
        }
        let file_name = database_path.file_name().and_then(|name| name.to_str()).ok_or_else(invalid)?;
        match leftovers::file_kind(file_name, &self.name) {
            Some(Kind::Backup | Kind::MigrationOriginal | Kind::Damaged) => {
                Ok(database_path.with_file_name(&self.name))
            }
            _ => Err(invalid()),
        }
    }
}

/// Which password a backup opens with, compared with the database's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PasswordEra {
    /// The same key block as the database: the current password (and the
    /// session's key opens it without the password).
    Current,
    /// Another key block: another password than the database's now (each
    /// password change makes a new one). Not necessarily an older one: a
    /// restored backup brings back the password it was made with, so the
    /// backups made since have another one.
    Other,
    /// Not known: the file or the database is no database file, or could
    /// not be read.
    Unknown,
}

/// One backup, as [`crate::list_backups`] finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupEntry {
    pub id: BackupId,
    pub kind: BackupKind,
    /// When its content was the database: the time in its name, else its
    /// modification time.
    pub made: SystemTime,
    /// Its size in bytes (a hard link counts its full size).
    pub size: u64,
    /// Whether its header is a Kontofux database's (it may still be
    /// damaged further in, or written by a newer version).
    pub is_database: bool,
    pub password: PasswordEra,
}

/// Most backups of one reason made in the same second (`-2` … `-9`).
const MAX_SAME_SECOND: u32 = 9;

/// A backup dated further in the future than this (a clock set back since)
/// is never pruned and doesn't count as the newest automatic one.
const FUTURE_TOLERANCE: Duration = Duration::from_secs(86_400);

/// The directory of backups next to the database file at `database_path`.
pub(crate) fn dir_beside(database_path: &Path) -> PathBuf {
    database_path.with_file_name("backups")
}

/// The name of a backup made at `time` for `reason`, the `n`th of them in
/// that second: `<stamp>-<reason>.kfxdb`, from the second on
/// `<stamp>-<reason>-<n>.kfxdb`.
fn file_name(time: SystemTime, reason: BackupReason, n: u32) -> String {
    match n {
        1 => format!("{}-{}.kfxdb", utc_stamp(time), reason.name()),
        n => format!("{}-{}-{n}.kfxdb", utc_stamp(time), reason.name()),
    }
}

/// The time and reason in a backup's file name made by [`file_name`];
/// `None` for any other name.
fn parse_name(name: &str) -> Option<(SystemTime, BackupReason)> {
    let rest = name.strip_suffix(".kfxdb")?;
    let (stamp, reason) = (rest.get(..STAMP_LEN)?, rest.get(STAMP_LEN..)?.strip_prefix('-')?);
    let time = parse_stamp(stamp)?;
    if let Some(reason) = BackupReason::from_name(reason) {
        return Some((time, reason));
    }
    // `<reason>-<n>`, `n` one digit from 2 on.
    let (reason, n) = reason.rsplit_once('-')?;
    let numbered = n.len() == 1 && n.parse::<u32>().is_ok_and(|n| (2..=MAX_SAME_SECOND).contains(&n));
    numbered.then_some((time, BackupReason::from_name(reason)?))
}

/// Length of a [`utc_stamp`].
const STAMP_LEN: usize = "YYYY-MM-DDTHHMMSSZ".len();

/// The time a [`utc_stamp`] names.
fn parse_stamp(stamp: &str) -> Option<SystemTime> {
    let (date, clock) = stamp.split_once('T')?;
    let clock = clock.strip_suffix('Z')?;
    if clock.len() != 6 || !clock.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let date = Date::parse_iso(date)?;
    let field = |at: usize| clock[at..at + 2].parse::<u64>().ok();
    let (hours, minutes, seconds) = (field(0)?, field(2)?, field(4)?);
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    let days = u64::try_from(date.day_number()).ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(days * 86_400 + hours * 3600 + minutes * 60 + seconds))
}

/// Keeps the database file at `database_path` as a backup made at `now`
/// for `reason`, in [`dir_beside`] it (created owner-only): a hard link,
/// else a copy (see [`fs_atomic::link_or_copy`]); never replacing another
/// backup. Returns where it is.
pub(crate) fn keep(database_path: &Path, now: SystemTime, reason: BackupReason) -> io::Result<PathBuf> {
    place_numbered(database_path, now, reason, |target| {
        fs_atomic::link_or_copy(database_path, target).map(|_: Placed| ())
    })
}

/// Writes `sealed` (a complete database file, the database as it was at
/// `taken`) as a backup made at `taken` for `reason`, never replacing
/// another backup. Its modification time is `taken`, not the time it is
/// written: a save that drops a document after `taken` but before the
/// backup is written must not date it before the backup (it would be
/// collected while the backup still needs it). Returns where it is.
pub(crate) fn keep_bytes(
    database_path: &Path,
    taken: SystemTime,
    reason: BackupReason,
    sealed: &[u8],
) -> io::Result<PathBuf> {
    place_numbered(database_path, taken, reason, |target| fs_atomic::write_new_atomically_dated(target, sealed, taken))
}

/// Puts a backup in place with `place` under the first free name of
/// [`file_name`] for `now` and `reason`.
fn place_numbered(
    database_path: &Path,
    now: SystemTime,
    reason: BackupReason,
    mut place: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let dir = dir_beside(database_path);
    for n in 1..=MAX_SAME_SECOND {
        let target = dir.join(file_name(now, reason, n));
        match place(&target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// The backups of the database at `database_path`, newest first: the
/// regular files in `backups/` (but temp files of writes in flight) and
/// the copies next to the database. Which password each opens with is told
/// by comparing its key block with `reference_key_block` (the session's),
/// or else with the database file's. Reads only the first bytes of each
/// file, decrypts nothing.
pub(crate) fn list(database_path: &Path, reference_key_block: Option<&[u8]>) -> io::Result<Vec<BackupEntry>> {
    let main_header;
    let reference = match reference_key_block {
        Some(block) => Some(block),
        None => {
            main_header = read_header(database_path).ok().flatten();
            main_header.as_deref().and_then(crate::crypto::file_key_block)
        }
    };
    let mut entries = Vec::new();
    for (name, metadata) in regular_entries(&dir_beside(database_path))? {
        if is_temp_file(&name) {
            continue;
        }
        let (kind, made) = match parse_name(&name) {
            Some((made, reason)) => (BackupKind::Made(reason), made),
            None => (BackupKind::Unknown, metadata.modified().unwrap_or(UNIX_EPOCH)),
        };
        let path = dir_beside(database_path).join(&name);
        entries.push(entry(BackupId { in_backups: true, name }, kind, made, &metadata, &path, reference));
    }
    let file_name = database_path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    for (name, metadata) in regular_entries(database_path.parent().unwrap_or(Path::new("")))? {
        let kind = match leftovers::file_kind(file_name, &name) {
            Some(Kind::Backup) => BackupKind::Previous,
            Some(Kind::MigrationOriginal) => {
                let schema = leftovers::migration_original_schema(&name[file_name.len()..]);
                BackupKind::Original { schema: schema.unwrap_or(0) }
            }
            Some(Kind::Damaged) => BackupKind::Damaged,
            _ => continue,
        };
        let made = metadata.modified().unwrap_or(UNIX_EPOCH);
        let path = database_path.with_file_name(&name);
        entries.push(entry(BackupId { in_backups: false, name }, kind, made, &metadata, &path, reference));
    }
    entries.sort_by(|a, b| b.made.cmp(&a.made).then_with(|| b.id.name.cmp(&a.id.name)));
    Ok(entries)
}

fn entry(
    id: BackupId,
    kind: BackupKind,
    made: SystemTime,
    metadata: &fs::Metadata,
    path: &Path,
    reference: Option<&[u8]>,
) -> BackupEntry {
    let header = read_header(path).ok().flatten();
    let key_block = header.as_deref().filter(|header| crate::crypto::payload_nonce(header).is_some());
    let password = match (key_block.and_then(crate::crypto::file_key_block), reference) {
        (Some(block), Some(reference)) if block == reference => PasswordEra::Current,
        (Some(_), Some(_)) => PasswordEra::Other,
        _ => PasswordEra::Unknown,
    };
    BackupEntry { id, kind, made, size: metadata.len(), is_database: key_block.is_some(), password }
}

/// The first bytes of the file at `path` (enough for its key block and
/// payload nonce); `None` if it doesn't exist.
pub(crate) fn read_header(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(crate::crypto::HEADER_BYTES as u64).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// The regular files in `dir` (never through a symlink) with UTF-8 names
/// and their metadata; none if `dir` doesn't exist.
fn regular_entries(dir: &Path) -> io::Result<Vec<(String, fs::Metadata)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        let metadata = entry.metadata()?;
        if metadata.file_type().is_file() {
            found.push((name, metadata));
        }
    }
    Ok(found)
}

/// The time of the newest automatic backup of the database at
/// `database_path` (by the time in its name), leaving out those dated more
/// than a day after `now`; `None` without one.
pub(crate) fn newest_automatic(database_path: &Path, now: SystemTime) -> io::Result<Option<SystemTime>> {
    let latest = now + FUTURE_TOLERANCE;
    Ok(regular_entries(&dir_beside(database_path))?
        .into_iter()
        .filter_map(|(name, _)| parse_name(&name))
        .filter(|&(made, reason)| reason.class() == BackupClass::Automatic && made <= latest)
        .map(|(made, _)| made)
        .max())
}

/// Which of `made` (the times of the backups of one class, any order) to
/// delete so that the newest `keep` stay: the indices of the older ones.
/// The one named `just_made` (the backup that called for the pruning)
/// is never deleted and counts as the newest, whatever its time says (a
/// clock set back dates it before older ones). Nor is the newest of the
/// others deleted (also with `keep` 0), nor one dated more than a day
/// after `now` (the clock was set back; it is not counted either).
pub(crate) fn to_prune(made: &[(SystemTime, &str)], keep: usize, now: SystemTime, just_made: &str) -> Vec<usize> {
    let latest = now + FUTURE_TOLERANCE;
    let is_just_made = |i: usize| made[i].1 == just_made;
    let keep_others = if (0..made.len()).any(is_just_made) { keep.saturating_sub(1) } else { keep };
    let mut candidates: Vec<usize> = (0..made.len()).filter(|&i| made[i].0 <= latest && !is_just_made(i)).collect();
    // Newest first; the name orders those of the same second.
    candidates.sort_by(|&a, &b| made[b].cmp(&made[a]));
    candidates.into_iter().skip(keep_others.max(1)).collect()
}

/// Deletes the backups of `class` in `backups/` of the database at
/// `database_path` beyond the newest `keep` (see [`to_prune`]), after the
/// backup at `just_made` was made (never deleted); never one of
/// [`BackupClass::Kept`]. Returns how many were deleted.
pub(crate) fn prune(
    database_path: &Path,
    class: BackupClass,
    keep: usize,
    now: SystemTime,
    just_made: &Path,
) -> io::Result<usize> {
    if class == BackupClass::Kept {
        return Ok(0);
    }
    let dir = dir_beside(database_path);
    let just_made = just_made.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let found: Vec<(SystemTime, String)> = regular_entries(&dir)?
        .into_iter()
        .filter_map(|(name, _)| parse_name(&name).filter(|(_, reason)| reason.class() == class).map(|(t, _)| (t, name)))
        .collect();
    let made: Vec<(SystemTime, &str)> = found.iter().map(|(time, name)| (*time, name.as_str())).collect();
    let mut deleted = 0;
    for index in to_prune(&made, keep, now, just_made) {
        match fs::remove_file(dir.join(made[index].1)) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if deleted > 0 {
        fs_atomic::sync_dir(&dir)?;
    }
    Ok(deleted)
}

/// Deletes the backup `id` of the database at `database_path`, durably;
/// one that is gone already counts as deleted.
pub(crate) fn delete(database_path: &Path, id: &BackupId) -> io::Result<()> {
    let path = id.path(database_path)?;
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    fs_atomic::sync_dir(path.parent().unwrap_or(Path::new("")))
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

        let kept: Vec<PathBuf> =
            (0..MAX_SAME_SECOND).map(|_| keep(&path, now, BackupReason::SetAside).unwrap()).collect();

        assert_eq!(kept[0], dir.join("backups").join("2026-12-16T090507Z-set-aside.kfxdb"));
        assert_eq!(kept[1], dir.join("backups").join("2026-12-16T090507Z-set-aside-2.kfxdb"));
        assert_eq!(kept[8], dir.join("backups").join("2026-12-16T090507Z-set-aside-9.kfxdb"));
        assert_eq!(keep(&path, now, BackupReason::SetAside).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let other = keep(&path, now, BackupReason::BeforePasswordChange).unwrap();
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
    fn names_are_parsed_back_into_time_and_reason() {
        let now = UNIX_EPOCH + Duration::from_secs(1_797_411_907);
        for reason in BackupReason::ALL {
            for n in [1, 2, 9] {
                assert_eq!(parse_name(&file_name(now, reason, n)), Some((now, reason)), "{reason:?} {n}");
            }
        }
        for other in [
            "2026-12-16T090507Z-daily",
            "2026-12-16T090507Z-daily.kfxdb.bak",
            "2026-12-16T090507Z-weekly.kfxdb",
            "2026-12-16T090507Z-daily-1.kfxdb",
            "2026-12-16T090507Z-daily-10.kfxdb",
            "2026-12-16T090507Z-daily-02.kfxdb",
            "2026-12-16T250507Z-daily.kfxdb",
            "2026-13-16T090507Z-daily.kfxdb",
            "2026-12-16 090507Z-daily.kfxdb",
            "2026-12-16T090507-daily.kfxdb",
            "2026-12-16T090507Zdaily.kfxdb",
            ".2026-12-16T090507Z-daily.kfxdb.tmp-1-ab",
            "",
        ] {
            assert_eq!(parse_name(other), None, "{other}");
        }
    }

    #[test]
    fn every_reason_has_its_class() {
        use BackupReason::*;
        let classes: Vec<BackupClass> = BackupReason::ALL.into_iter().map(BackupReason::class).collect();
        assert_eq!(classes.iter().filter(|&&class| class == BackupClass::Automatic).count(), 1);
        assert_eq!(Daily.class(), BackupClass::Automatic);
        let before_changes = [
            BeforeImport,
            BeforeAccountDeletion,
            BeforeCategoryDeletion,
            BeforeStatementDeletion,
            BeforeSourceSwitch,
            BeforePasswordChange,
            BeforeRestore,
        ];
        for reason in before_changes {
            assert_eq!(reason.class(), BackupClass::BeforeChange, "{reason:?}");
        }
        for reason in [Manual, SetAside, Replaced] {
            assert_eq!(reason.class(), BackupClass::Kept, "{reason:?}");
        }
        for kind in [BackupKind::Previous, BackupKind::Original { schema: 1 }, BackupKind::Damaged, BackupKind::Unknown]
        {
            assert_eq!(kind.class(), BackupClass::Kept, "{kind:?}");
        }
    }

    /// The newest `keep` stay, the newest always; a backup dated more than
    /// a day ahead (the clock was set back) is never pruned nor counted.
    #[test]
    fn pruning_keeps_the_newest_and_never_one_from_the_future() {
        let day = |n: u64| UNIX_EPOCH + Duration::from_secs(n * 86_400);
        let made = [(day(3), "c"), (day(1), "a"), (day(5), "e"), (day(2), "b"), (day(4), "d")];
        let pruned = |keep, now| {
            let mut names: Vec<&str> = to_prune(&made, keep, now, "").into_iter().map(|i| made[i].1).collect();
            names.sort_unstable();
            names
        };

        assert_eq!(pruned(3, day(5)), ["a", "b"]);
        assert_eq!(pruned(5, day(5)), Vec::<&str>::new());
        assert_eq!(pruned(0, day(5)), ["a", "b", "c", "d"], "never the newest");
        assert_eq!(pruned(2, day(2)), ["a"], "d and e are over a day ahead: c and b stay");
        let same_second = [(day(1), "x-2"), (day(1), "x")];
        assert_eq!(to_prune(&same_second, 1, day(1), ""), [1], "the name orders one second");
    }

    /// The backup just made stays and counts as the newest, also when a
    /// clock set back dates it before the others.
    #[test]
    fn pruning_never_deletes_the_backup_just_made() {
        let hour = |n: u64| UNIX_EPOCH + Duration::from_secs(n * 3600);
        // Five made "later" (by a clock that was ahead), then "new" at hour 10.
        let made =
            [(hour(12), "a"), (hour(12), "b"), (hour(13), "c"), (hour(13), "d"), (hour(14), "e"), (hour(10), "new")];
        let pruned = |keep| {
            let mut names: Vec<&str> = to_prune(&made, keep, hour(10), "new").into_iter().map(|i| made[i].1).collect();
            names.sort_unstable();
            names
        };

        assert_eq!(pruned(5), ["a"], "the oldest of the others goes, the new one counts as newest");
        assert_eq!(pruned(1), ["a", "b", "c", "d"], "the newest of the others stays too");
        assert_eq!(pruned(0), ["a", "b", "c", "d"]);
        assert_eq!(to_prune(&made, 6, hour(10), "new"), Vec::<usize>::new());
    }

    /// The list names every backup with its kind, time, size and password
    /// era, newest first; temp files and directories are no backups.
    #[test]
    fn the_list_names_every_backup_and_its_password() {
        use std::fs;

        let dir = crate::test_util::TempDir::new("backups-list");
        let path = dir.join("db.kfxdb");
        let key = crate::crypto::DatabaseKey::create("pw", crate::crypto::TEST_KDF).unwrap();
        let other = crate::crypto::DatabaseKey::create("old", crate::crypto::TEST_KDF).unwrap();
        let sealed = |key| crate::crypto::seal(key, 3, b"x").unwrap();
        fs::write(&path, sealed(&key)).unwrap();
        fs::create_dir(dir.join("backups")).unwrap();
        fs::write(dir.join("backups/2026-12-02T000000Z-daily.kfxdb"), sealed(&key)).unwrap();
        fs::write(dir.join("backups/2026-12-01T000000Z-before-password-change.kfxdb"), sealed(&other)).unwrap();
        fs::write(dir.join("backups/notes.txt"), b"mine").unwrap();
        fs::write(dir.join("backups/.2026-12-03T000000Z-daily.kfxdb.tmp-1-ab"), b"half").unwrap();
        fs::create_dir(dir.join("backups/folder")).unwrap();
        fs::write(dir.join("db.kfxdb.bak"), sealed(&key)).unwrap();
        fs::write(dir.join("db.kfxdb.v2.bak"), sealed(&other)).unwrap();
        fs::write(dir.join("db.kfxdb.damaged"), b"broken").unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(86_400);
        for name in ["db.kfxdb.bak", "db.kfxdb.v2.bak", "db.kfxdb.damaged", "backups/notes.txt"] {
            File::options().write(true).open(dir.join(name)).unwrap().set_modified(old).unwrap();
        }

        let entries = list(&path, None).unwrap();

        let summary: Vec<(&str, BackupKind, PasswordEra)> =
            entries.iter().map(|entry| (entry.id.file_name(), entry.kind, entry.password)).collect();
        assert_eq!(
            summary[..2],
            [
                ("2026-12-02T000000Z-daily.kfxdb", BackupKind::Made(BackupReason::Daily), PasswordEra::Current),
                (
                    "2026-12-01T000000Z-before-password-change.kfxdb",
                    BackupKind::Made(BackupReason::BeforePasswordChange),
                    PasswordEra::Other
                ),
            ]
        );
        let mut rest = summary[2..].to_vec();
        rest.sort_by_key(|entry| entry.0);
        assert_eq!(
            rest,
            [
                ("db.kfxdb.bak", BackupKind::Previous, PasswordEra::Current),
                ("db.kfxdb.damaged", BackupKind::Damaged, PasswordEra::Unknown),
                ("db.kfxdb.v2.bak", BackupKind::Original { schema: 2 }, PasswordEra::Other),
                ("notes.txt", BackupKind::Unknown, PasswordEra::Unknown),
            ]
        );
        assert_eq!(entries[0].made, parse_stamp("2026-12-02T000000Z").unwrap());
        assert_eq!(entries[0].size, sealed(&key).len() as u64);
        let databases: Vec<bool> = entries.iter().map(|entry| entry.is_database).collect();
        assert_eq!(databases.iter().filter(|&&is| is).count(), 4, "all but the damaged file and notes.txt");
        assert!(entries[2..].iter().all(|entry| entry.made == old), "the others by their time");
        let with_other = list(&path, Some(other.key_block().as_slice())).unwrap();
        assert_eq!(with_other[0].password, PasswordEra::Other, "compared with the given key block");
    }

    #[test]
    fn only_listed_backups_can_be_deleted() {
        let dir = crate::test_util::TempDir::new("backups-delete");
        let path = dir.join("db.kfxdb");
        std::fs::write(&path, b"database").unwrap();
        std::fs::write(dir.join("db.kfxdb.bak"), b"previous").unwrap();
        let kept = keep(&path, UNIX_EPOCH, BackupReason::Manual).unwrap();
        let entries = list(&path, None).unwrap();
        assert_eq!(entries.len(), 2);

        for entry in &entries {
            delete(&path, &entry.id).unwrap();
        }
        delete(&path, &entries[0].id).unwrap();

        assert!(!kept.exists() && !dir.join("db.kfxdb.bak").exists());
        assert!(path.exists());
        for name in ["../db.kfxdb", "db.kfxdb", ".hidden", "", "a/b", "settings.xml"] {
            for in_backups in [true, false] {
                let id = BackupId { in_backups, name: name.into() };
                let allowed = in_backups && ["db.kfxdb", "settings.xml"].contains(&name);
                assert_eq!(id.path(&path).is_ok(), allowed, "{name} {in_backups}");
            }
        }
        assert!(path.exists(), "the database next to the backups is none of them");
    }

    #[test]
    fn the_newest_automatic_backup_is_found_by_its_name() {
        let dir = crate::test_util::TempDir::new("backups-newest");
        let path = dir.join("db.kfxdb");
        let day = |n: u64| UNIX_EPOCH + Duration::from_secs(n * 86_400);
        assert_eq!(newest_automatic(&path, day(10)).unwrap(), None);
        std::fs::create_dir(dir.join("backups")).unwrap();
        for name in
            ["1970-01-03T000000Z-daily.kfxdb", "1970-01-05T000000Z-manual.kfxdb", "1970-01-30T000000Z-daily.kfxdb"]
        {
            std::fs::write(dir.join("backups").join(name), b"x").unwrap();
        }
        assert_eq!(newest_automatic(&path, day(10)).unwrap(), Some(day(2)), "the future one doesn't count");
        assert_eq!(newest_automatic(&path, day(29)).unwrap(), Some(day(29)));
    }

    #[test]
    fn the_backups_directory_is_beside_the_database() {
        let path = Path::new("data").join("database.kfxdb");
        assert_eq!(dir_beside(&path), Path::new("data").join("backups"));
    }
}
