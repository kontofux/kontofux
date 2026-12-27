/* storage.rs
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

// Creating, opening and saving the database file: ties together the
// encryption envelope (`crypto`), the schema encoding (`schema`) and
// crash-safe file writes (`fs_atomic`).
//
// Kontofux never edits the database file in place: every save writes a new
// file and renames it over the old one. So a hard link to the file keeps
// that version for good, at no cost until the next save, and backups are
// made by linking (or, where the file system has no hard links, copying)
// the file as it is on disk. Before the file on disk is linked or rotated,
// its bytes are compared with what this session last read or wrote (a
// BLAKE2s hash): a file that rotted on disk or was edited in place never
// replaces a good backup.
//
// Files next to `database.kfxdb`:
//   - `database.kfxdb.lock`: locked (`File::try_lock`) for as long as a session has the
//     database open, so a second Kontofux process gets `Locked` instead of
//     overwriting the first one's changes. Never deleted (deleting a lock
//     file races with whoever opens it next).
//   - `database.kfxdb.bak`: the previous generation. The first save of a
//     session moves the version the session started from there (a link,
//     replacing the older one), so a damaged file or a bad change costs at
//     most one session.
//   - `database.kfxdb.v<N>.bak`: the original file of a database written by
//     an older schema version N (`.v1.bak`, `.v2.bak`), linked there as soon
//     as it opened (where the file system has no links: written before the
//     first save of the migrated database). Never overwritten (a later
//     migration of the same file keeps the first one).
//   - `backups/`: backups with a time and a reason in their names
//     (`backups.rs`): the automatic one, linked by the first save of a day
//     (`<time>-daily.kfxdb`, see `BackupPolicy`), those made before risky
//     changes (`DatabaseFile::back_up`), the file before a save that
//     changed its password (`<time>-before-password-change.kfxdb`), the
//     database a restore replaced (`<time>-before-restore.kfxdb`) and a
//     file replaced from outside that a session then saved over
//     (`<time>-replaced.kfxdb`, `DatabaseFile::adopt_outside_version`).
//   - `.database.kfxdb.tmp-*` (and `.database.kfxdb.bak.tmp-*`,
//     `.database.kfxdb.v<N>.bak.tmp-*`, `backups/.*.kfxdb.tmp-*`): temp files
//     of writes in flight; leftovers of a crash are complete old copies and
//     are deleted when the database is next opened (under the lock, so no
//     write can be in flight).
//
// Backups are never deleted or rewritten because of a password or PIN
// change: each keeps the password and the remembered PINs it was made
// with, until the user deletes it (docs/threat-model.md).

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blake2::{Blake2s256, Digest};

use crate::backups::{self, BackupClass, BackupId, BackupReason};
use crate::crypto::{self, DatabaseKey, KdfParams, NONCE_LEN};
use crate::error::{DatabaseError, IoAction};
use crate::fs_atomic::{self, write_new_atomically};
use crate::leftovers;
use crate::schema;
use crate::{BlobId, BlobStore, Database, Date, Timestamp};

/// An opened database together with the key needed to save it again and
/// the file it is saved to.
#[derive(Debug)]
pub struct UnlockedDatabase {
    pub database: Database,
    pub key: DatabaseKey,
    pub file: DatabaseFile,
    /// The file was written by an older schema and converted when it was
    /// read: the first save writes the new format.
    pub conversion: Option<Conversion>,
}

/// A database file written by an older Kontofux, converted when it was
/// opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    /// The schema version it was written with.
    pub from_schema: u32,
    /// Where the original file is kept (`<name>.v<N>.bak`, or
    /// `<name>.v<N>-<k>.bak` if an earlier conversion kept another file
    /// under that name; written before the first save where it could not be
    /// linked when opening). Older Kontofux versions can still open it.
    pub original: PathBuf,
}

/// The database file of an unlocked session: holds the lock that keeps
/// other Kontofux processes away from it (released when this is dropped)
/// and remembers what this session last read or wrote, to refuse
/// overwriting a file replaced from outside and to manage the backups.
///
/// Saves through one `DatabaseFile` are serialised internally.
pub struct DatabaseFile {
    path: PathBuf,
    /// Held for the lock; closing it releases the lock.
    _lock: File,
    state: Mutex<FileState>,
    /// Counts the versions of the file this session wrote or adopted;
    /// changed only while `state` is locked, read also without.
    version: AtomicU64,
}

/// A version of a session's database file (see [`DatabaseFile::version`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileVersion(u64);

impl fmt::Debug for DatabaseFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseFile").field("path", &self.path).finish_non_exhaustive()
    }
}

/// BLAKE2s-256 of a whole file.
type FileHash = [u8; 32];

struct FileState {
    /// Payload nonce of the file as this session last read or wrote it;
    /// changes with every save, so a different one on disk means someone
    /// else wrote the file.
    payload_nonce: Option<[u8; NONCE_LEN]>,
    /// The file's bytes as this session last read or wrote them: the file
    /// on disk is linked or rotated only while it still has exactly these.
    hash: FileHash,
    /// The key block (password, KDF parameters) of the version on disk: a
    /// save with another one changes the password.
    key_block: Vec<u8>,
    /// Whether this session's first save happened (it rotates the version
    /// the session started from to `.bak`; later saves leave `.bak` alone).
    first_save_done: bool,
    /// A key block whose saves keep no file from before in `backups/`:
    /// one a save already kept it for (a save that failed after keeping it
    /// is retried without another copy), or the open-time KDF upgrade's
    /// (the same password; its save may have failed, leaving the change to
    /// the next save).
    no_backup_for_key: Option<Vec<u8>>,
    /// The original of a database this session migrated from an older
    /// schema, if it could not be linked when opening: written before the
    /// first save.
    pending_original: Option<MigrationOriginal>,
    /// The attachment blobs the version on disk refers to: a save that
    /// drops one retires it first (`BlobStore::retire`).
    blobs: HashSet<BlobId>,
    /// The automatic backups and the free-space check; none until the app
    /// sets it.
    policy: Option<BackupPolicy>,
    /// The time of the newest automatic backup, once read (`None` inside:
    /// there is none).
    newest_automatic: Option<Option<SystemTime>>,
}

/// How a session's database file is backed up (set by the app from its
/// settings, see [`DatabaseFile::set_backup_policy`]).
#[derive(Debug, Clone, Copy)]
pub struct BackupPolicy {
    /// Whether a save links the file it replaces into `backups/` once
    /// `interval` has passed since the newest automatic backup.
    pub automatic: bool,
    /// The least time between two automatic backups.
    pub interval: Duration,
    /// How many automatic backups are kept (the oldest beyond are deleted
    /// once a new one is made).
    pub keep: usize,
    /// The free space on the file system of a directory, if known: a
    /// backup is skipped unless twice the database's size is free.
    pub available_space: fn(&Path) -> Option<u64>,
}

/// What a save did besides writing the file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SaveReport {
    /// The automatic backup, if one was due.
    pub automatic_backup: Option<Result<(), BackupError>>,
}

/// Why a backup was not made. A backup never fails or delays a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupError {
    /// Less than twice the database's size is free on its disk.
    NoSpace,
    /// The file on disk is not what this session last read or wrote (it
    /// rotted or was changed in place): it is no backup.
    Changed,
    /// Writing or linking it failed (logged).
    Failed,
}

/// Why [`DatabaseFile::copy_to`] made no copy.
#[derive(Debug)]
pub enum CopyError {
    /// The database file is not what this session last wrote (replaced
    /// from outside, or changed while it was copied).
    Changed,
    /// The destination is in the database's own folder (it would replace
    /// the database, a backup or a document), or (on Unix) another name of
    /// a file there (a hard link).
    IntoDataFolder,
    Io(io::Error),
    /// The destination already held a file (e.g. an earlier copy), which
    /// was emptied for the copy, and then the copy failed (why: the boxed
    /// [`CopyError::Changed`] or [`CopyError::Io`]). The earlier file is
    /// gone, deleted with the failed copy.
    EarlierFileLost(Box<CopyError>),
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CopyError::Changed => f.write_str("the database file is not what was last written"),
            CopyError::IntoDataFolder => f.write_str("the destination is in the database's folder"),
            CopyError::Io(e) => write!(f, "failed to copy the database file: {e}"),
            CopyError::EarlierFileLost(cause) => write!(f, "{cause}; the file that was there is lost"),
        }
    }
}

impl std::error::Error for CopyError {}

/// What [`DatabaseFile::adopt_outside_version`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideVersion {
    /// The file replaced from outside is kept in `backups/`; the next save
    /// replaces it.
    Kept,
    /// The file on disk is this session's own version, or there is none:
    /// nothing to keep.
    NotReplaced,
}

/// What a backup made with [`DatabaseFile::back_up`] holds.
#[derive(Debug, Clone, Copy)]
pub enum BackupSource<'a> {
    /// The database file (a link, else a copy), if it still is this version:
    /// for a database whose changes were all saved when
    /// [`DatabaseFile::version`] named it. [`BackupError::Changed`] once a
    /// later save replaced it: the file then holds what came after.
    File(FileVersion),
    /// This version of the database, sealed with this key (a new file):
    /// the version before a change that is not saved yet.
    Version { key: &'a DatabaseKey, database: &'a Database },
}

/// The original file of a migrated database, to be kept as `target`
/// (see [`keep_migration_original`]).
struct MigrationOriginal {
    target: PathBuf,
    bytes: Vec<u8>,
}

impl DatabaseFile {
    /// `sealed`: the file as just read or written, holding `database`;
    /// `pending_original`: a migrated database's original that still has to
    /// be kept.
    fn new(
        path: &Path,
        lock: File,
        sealed: &[u8],
        database: &Database,
        pending_original: Option<MigrationOriginal>,
    ) -> Self {
        DatabaseFile {
            path: path.to_path_buf(),
            _lock: lock,
            state: Mutex::new(FileState {
                payload_nonce: crypto::payload_nonce(sealed),
                hash: Blake2s256::digest(sealed).into(),
                key_block: crypto::file_key_block(sealed).unwrap_or_default().to_vec(),
                first_save_done: false,
                no_backup_for_key: None,
                pending_original,
                blobs: database.referenced_blobs(),
                policy: None,
                newest_automatic: None,
            }),
            version: AtomicU64::new(0),
        }
    }

    /// The version of the file as it is now, for a [`BackupSource::File`].
    /// Never waits for a save or a backup; while a save runs, it is the
    /// version before or after it.
    pub fn version(&self) -> FileVersion {
        FileVersion(self.version.load(Ordering::Acquire))
    }

    /// The file is another version from now on: what `state` says of it
    /// has changed.
    fn next_version(&self, _state: &mut FileState) {
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Backs the file up as `policy` says from the next save on.
    pub fn set_backup_policy(&self, policy: BackupPolicy) {
        self.state().policy = Some(policy);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FileState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps a backup for `reason` in `backups/` (see [`BackupSource`]),
    /// unless the disk is almost full; then deletes the oldest of its class
    /// beyond those kept ([`backups::KEEP_BEFORE_CHANGE`], the policy's
    /// number of automatic ones), never the new one. `taken` is when the
    /// version was the database (for [`BackupSource::Version`]: when its
    /// snapshot was taken, before the change it is kept for): the backup's
    /// name and time. Never replaces a backup. Serialised with the saves;
    /// does file I/O (a [`BackupSource::Version`] also encrypts): call it
    /// off the UI thread.
    pub fn back_up(
        &self,
        reason: BackupReason,
        taken: SystemTime,
        source: BackupSource<'_>,
    ) -> Result<(), BackupError> {
        let sealed = match source {
            BackupSource::File(_) => None,
            BackupSource::Version { key, database } => {
                let encoded = schema::encode(database).map_err(|e| failed(&e))?;
                Some(crypto::seal(key, schema::CURRENT_VERSION, &encoded).map_err(|e| failed(&e))?)
            }
        };
        let mut state = self.state();
        let made = match &sealed {
            Some(sealed) => {
                self.check_space(&state, sealed.len() as u64)?;
                backups::keep_bytes(&self.path, taken, reason, sealed)
            }
            None => {
                let current = read_header(&self.path).ok().flatten().and_then(|header| crypto::payload_nonce(&header));
                if matches!(source, BackupSource::File(version) if version != self.version())
                    || current.is_none()
                    || current != state.payload_nonce
                    || hash_file(&self.path).ok().flatten() != Some(state.hash)
                {
                    return Err(BackupError::Changed);
                }
                self.check_space(&state, fs::metadata(&self.path).map_or(0, |metadata| metadata.len()))?;
                backups::keep(&self.path, taken, reason)
            }
        };
        let made = made.map_err(|e| failed(&e))?;
        self.prune(&mut state, reason.class(), taken, &made);
        Ok(())
    }

    /// Copies the database file to `destination` ("Save a Copy"), a file
    /// the user chose outside the data folder: written in place (a file
    /// portal grants that one file, no temp file beside it), owner-only,
    /// synced. Only a file that is exactly what this session last wrote is
    /// copied ([`CopyError::Changed`] otherwise): it is hashed before the
    /// destination is touched and again as it is copied (the copy itself
    /// is not read back). A failed copy is deleted. A destination that
    /// already holds this very file (the database itself, or a link to it)
    /// is left as it is. Serialised with the saves: flush the changes
    /// first, and call it off the UI thread.
    pub fn copy_to(&self, destination: &Path) -> Result<(), CopyError> {
        let folder = parent(&self.path).map_err(CopyError::Io)?;
        if is_inside(destination, folder) {
            return Err(CopyError::IntoDataFolder);
        }
        let state = self.state();
        // Verified before the destination is touched: a destination that
        // is the database file itself must never be truncated.
        if hash_file(&self.path).map_err(CopyError::Io)? != Some(state.hash) {
            return Err(CopyError::Changed);
        }
        let source = File::open(&self.path).map_err(CopyError::Io)?;
        let mut target = fs_atomic::open_owner_only(destination).map_err(CopyError::Io)?;
        if hash_stream(&mut target, |_| Ok(())).map_err(CopyError::Io)? == state.hash {
            return target.sync_all().map_err(CopyError::Io);
        }
        // A path outside the folder may still name a backup or a document
        // in it (a hard link): it must not be written over either.
        if is_linked_into(&target, folder).map_err(CopyError::Io)? {
            return Err(CopyError::IntoDataFolder);
        }
        make_owner_only(&target);
        write_copy(target, destination, source, state.hash)
    }

    /// Lets this session save over a database file that was replaced from
    /// outside (the saves refuse it with [`DatabaseError::ChangedOnDisk`]):
    /// keeps that file in `backups/` (`<time>-replaced.kfxdb`, a link, else
    /// a copy; never deleted automatically, restorable with its own
    /// password) and takes it as the version on disk, so the next save
    /// replaces it. Nothing changes if keeping it fails: the file is never
    /// saved over without a copy.
    ///
    /// The kept copy, not the path, is what is adopted: a file replaced
    /// once more meanwhile has another nonce, and the next save refuses it
    /// again. `database` is the version the next save writes: the
    /// documents only it refers to are left alone, every other one is
    /// dated `now` (the outside version may refer to any of them; a dated
    /// document is kept while a backup may need it). Serialised with the
    /// saves; does file I/O:
    /// call it off the UI thread.
    ///
    /// A file still being written in place while it is kept is refused
    /// with [`DatabaseError::ChangedOnDisk`] (where it is copied, not
    /// linked, the copy may be partial).
    pub fn adopt_outside_version(&self, database: &Database, now: SystemTime) -> Result<OutsideVersion, DatabaseError> {
        self.adopt_outside_version_with(database, now, |path| backups::keep(path, now, BackupReason::Replaced))
    }

    /// [`Self::adopt_outside_version`], keeping the file with `keep` (a
    /// parameter so tests can change the file while it is kept).
    fn adopt_outside_version_with(
        &self,
        database: &Database,
        now: SystemTime,
        keep: impl FnOnce(&Path) -> io::Result<PathBuf>,
    ) -> Result<OutsideVersion, DatabaseError> {
        let read_error = |source| DatabaseError::Io { action: IoAction::Read, source };
        let mut state = self.state();
        match read_header(&self.path).map_err(read_error)? {
            Some(header) if crypto::payload_nonce(&header) != state.payload_nonce => {}
            // Gone (the next save writes it anew) or this session's own.
            _ => return Ok(OutsideVersion::NotReplaced),
        }
        let kept = keep(&self.path).map_err(|source| DatabaseError::Io { action: IoAction::Write, source })?;
        let header = backups::read_header(&kept).map_err(read_error)?;
        let hash = hash_file(&kept).map_err(read_error)?;
        let (Some(header), Some(hash)) = (header, hash) else {
            return Err(read_error(io::Error::from(io::ErrorKind::NotFound)));
        };
        // Without hard links the file is copied: if another program was
        // still writing it in place, the copy may be partial, while the
        // file later ends up with the same header. Only what is still
        // there in full is adopted; the copy stays (it may be all there is).
        if hash_file(&self.path).map_err(read_error)? != Some(hash) {
            log::warn!("The database file replaced from outside changed while it was kept; nothing adopted");
            return Err(DatabaseError::ChangedOnDisk);
        }

        let blobs = database.referenced_blobs();
        let replaced = fs::metadata(&kept).and_then(|metadata| metadata.modified()).ok();
        if let Err(e) = BlobStore::beside_database(&self.path).retire_all_but(&blobs, retire_time(now, replaced)) {
            log::warn!("Could not date the documents the replaced database may refer to: {e}");
        }
        state.payload_nonce = crypto::payload_nonce(&header);
        state.hash = hash;
        state.blobs = blobs;
        self.next_version(&mut state);
        // The version the session started from is gone: `.bak` keeps the
        // one it has, the replaced version is in `backups/`.
        state.first_save_done = true;
        log::info!("Kept the database file replaced from outside as a backup; the next save replaces it");
        Ok(OutsideVersion::Kept)
    }

    /// [`BackupError::NoSpace`] unless twice `size` is free where the
    /// backups go (as the policy's probe says; unknown: there is).
    fn check_space(&self, state: &FileState, size: u64) -> Result<(), BackupError> {
        let free = state.policy.and_then(|policy| (policy.available_space)(parent(&self.path).ok()?));
        match free {
            Some(free) if free < size.saturating_mul(2) => {
                log::warn!("No backup made: {free} bytes free, the database has {size}");
                Err(BackupError::NoSpace)
            }
            _ => Ok(()),
        }
    }

    /// Deletes the oldest backups of `class` beyond those kept, never
    /// `just_made` (logged, a failure changes nothing else).
    fn prune(&self, state: &mut FileState, class: BackupClass, now: SystemTime, just_made: &Path) {
        let keep = match class {
            BackupClass::Automatic => state.policy.map_or(usize::MAX, |policy| policy.keep),
            BackupClass::BeforeChange => backups::KEEP_BEFORE_CHANGE,
            BackupClass::Kept => return,
        };
        match backups::prune(&self.path, class, keep, now, just_made) {
            Ok(0) => {}
            Ok(deleted) => log::info!("Deleted {deleted} old backups ({class:?})"),
            Err(e) => log::warn!("Could not delete old backups: {e}"),
        }
    }

    /// Whether the automatic backup is due at `now` (reads the newest
    /// once).
    fn automatic_backup_due(&self, state: &mut FileState, now: SystemTime) -> bool {
        let Some(policy) = state.policy.filter(|policy| policy.automatic) else {
            return false;
        };
        let newest = match state.newest_automatic {
            Some(newest) => newest,
            None => match backups::newest_automatic(&self.path, now) {
                Ok(newest) => *state.newest_automatic.insert(newest),
                Err(e) => {
                    log::warn!("Could not look for automatic backups: {e}");
                    return false;
                }
            },
        };
        newest.is_none_or(|newest| newest.checked_add(policy.interval).is_none_or(|due| now >= due))
    }

    /// Links the file on disk (just checked to be what this session last
    /// wrote) as the automatic backup at `now`.
    fn keep_automatic_backup(&self, state: &mut FileState, now: SystemTime) -> Result<(), BackupError> {
        self.check_space(state, fs::metadata(&self.path).map_or(0, |metadata| metadata.len()))?;
        let made = backups::keep(&self.path, now, BackupReason::Daily).map_err(|e| failed(&e))?;
        state.newest_automatic = Some(Some(now));
        self.prune(state, BackupClass::Automatic, now, &made);
        Ok(())
    }

    /// Encrypts `database` with `key` and atomically replaces the file
    /// (see the module comment for the backups and the lock). Refuses with
    /// [`DatabaseError::ChangedOnDisk`] if the file is no longer the
    /// version this session read or last wrote.
    pub(crate) fn save(&self, key: &DatabaseKey, database: &Database) -> Result<SaveReport, DatabaseError> {
        self.save_at(key, database, SystemTime::now(), PasswordChange::KeepBackup)
    }

    /// [`Self::save`] at `now` (the time a backup is named after, and
    /// dropped attachments are retired at).
    fn save_at(
        &self,
        key: &DatabaseKey,
        database: &Database,
        now: SystemTime,
        password_change: PasswordChange,
    ) -> Result<SaveReport, DatabaseError> {
        self.save_with(key, database, now, password_change, hash_file, |tmp, path| fs::rename(tmp, path))
    }

    /// [`Self::save_at`], hashing the file on disk with `hash_on_disk` and
    /// publishing the written file with `publish` (tests make them fail).
    fn save_with(
        &self,
        key: &DatabaseKey,
        database: &Database,
        now: SystemTime,
        password_change: PasswordChange,
        hash_on_disk: impl FnOnce(&Path) -> io::Result<Option<FileHash>>,
        publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<SaveReport, DatabaseError> {
        let blobs = database.referenced_blobs();
        let sealed = crypto::seal(key, schema::CURRENT_VERSION, &schema::encode(database)?)?;
        let new_hash: FileHash = Blake2s256::digest(&sealed).into();
        let read_error = |source| DatabaseError::Io { action: IoAction::Read, source };
        let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
        let mut state = self.state();
        let mut report = SaveReport::default();

        let on_disk = read_header(&self.path).map_err(read_error)?;
        if let Some(header) = &on_disk {
            if crypto::payload_nonce(header) != state.payload_nonce {
                return Err(DatabaseError::ChangedOnDisk);
            }
        }
        let rotate = !state.first_save_done;
        let new_key_block = key.key_block().as_slice();
        if password_change == PasswordChange::NoBackup {
            state.no_backup_for_key = Some(new_key_block.to_vec());
        }
        let changes_password =
            state.key_block != new_key_block && state.no_backup_for_key.as_deref() != Some(new_key_block);
        let automatic = on_disk.is_some() && self.automatic_backup_due(&mut state, now);
        if automatic {
            // Tried once per interval: one that can't be made (a full
            // disk) is tried again after it, not at every save.
            state.newest_automatic = Some(Some(now));
        }
        if on_disk.is_some() && (rotate || changes_password || automatic) {
            // A file that can't be read whole is no backup, but the save
            // replaces it all the same: failing would keep every later
            // save of the session from reaching the disk.
            match hash_on_disk(&self.path) {
                Ok(Some(hash)) if hash == state.hash => {
                    // One switch for every "before ..." backup: a user who
                    // turned backups off wants no copy with the old password.
                    if changes_password && state.policy.is_none_or(|policy| policy.automatic) {
                        // Best effort: a backup never fails a save.
                        match backups::keep(&self.path, now, BackupReason::BeforePasswordChange) {
                            Ok(made) => {
                                state.no_backup_for_key = Some(new_key_block.to_vec());
                                self.prune(&mut state, BackupClass::BeforeChange, now, &made);
                            }
                            Err(e) => log::warn!("Could not keep the database from before the password change: {e}"),
                        }
                    }
                    if automatic {
                        report.automatic_backup = Some(self.keep_automatic_backup(&mut state, now));
                    }
                    if rotate {
                        fs_atomic::replace_with_link_or_copy(&self.path, &sibling(&self.path, ".bak"))
                            .map_err(write_error)?;
                    }
                }
                Ok(_) => {
                    log::warn!(
                        "The database file is not what was last read or written, although its version is: not keeping it as a backup"
                    );
                    report.automatic_backup = automatic.then_some(Err(BackupError::Changed));
                }
                Err(e) => {
                    log::warn!("Could not read the database file to keep it as a backup: {e}");
                    report.automatic_backup = automatic.then_some(Err(BackupError::Changed));
                }
            }
        }
        state.first_save_done = true;

        if let Some(original) = &state.pending_original {
            match write_new_atomically(&original.target, &original.bytes) {
                // The name was free when the database opened: only another
                // program can have taken it since.
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(write_error(e)),
            }
            state.pending_original = None;
        }

        // Before publishing: a crash afterwards only leaves a blob dated
        // later than it had to be, never one that looks older than the
        // backups that may still refer to it. A blob that can't be dated
        // fails no save (that would keep every later one from reaching the
        // disk); it keeps the time it was written, as before 0.0.6, and may
        // be collected while an older backup still refers to it.
        let store = BlobStore::beside_database(&self.path);
        let replaced = on_disk.as_ref().and_then(|_| fs::metadata(&self.path).and_then(|m| m.modified()).ok());
        let retired_at = retire_time(now, replaced);
        for &dropped in state.blobs.difference(&blobs) {
            if let Err(e) = store.retire(dropped, retired_at) {
                log::warn!("Could not date a document the database no longer refers to: {e}");
            }
        }

        let written = fs_atomic::write_via_temp_file(&self.path, &sealed, publish);
        let new_nonce = crypto::payload_nonce(&sealed);
        // An error after the rename (directory fsync) still published it.
        if written.is_ok() || read_current_nonce(&self.path) == new_nonce {
            state.payload_nonce = new_nonce;
            state.hash = new_hash;
            state.key_block = key.key_block().to_vec();
            state.blobs = blobs;
            self.next_version(&mut state);
        }
        written.map_err(write_error)?;
        Ok(report)
    }
}

/// Logs what [`Database::consistency_report`] finds in a database just
/// read (kinds and counts only; never fatal), then moves the id counters
/// that are behind past the ids in use and clears the links of accounts to
/// accounts they can't be copies of (both saved with the next change).
fn check_read_database(what: &str, database: &mut Database) {
    let report = database.consistency_report();
    if !report.is_clean() {
        log::warn!("{what} does not hold together ({} inconsistencies): {report}", report.total());
    }
    let raised = database.raise_counters_behind();
    if raised > 0 {
        log::info!("Moved {raised} id counters past the ids in use");
    }
    let cleared = database.clear_invalid_same_as();
    if cleared > 0 {
        log::info!("Cleared {cleared} links of accounts to accounts they can't be copies of");
    }
}

/// [`BackupError::Failed`], logging `error`.
fn failed(error: &dyn fmt::Display) -> BackupError {
    log::warn!("Could not make a backup: {error}");
    BackupError::Failed
}

/// When a save at `now` retires the blobs it drops: later than the content
/// of the file it replaces (last modified at `replaced`), also when the
/// clock was set back, as every backup that may refer to them has that
/// content's time or an earlier one.
fn retire_time(now: SystemTime, replaced: Option<SystemTime>) -> SystemTime {
    replaced.and_then(|replaced| replaced.checked_add(Duration::from_secs(1))).map_or(now, |after| now.max(after))
}

/// Whether a save that changes the key block keeps the file from before
/// in `backups/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasswordChange {
    /// A new password: keep a backup that opens with the old one.
    KeepBackup,
    /// Only stronger KDF parameters (the same password): the rotation to
    /// `.bak` keeps the version from before.
    NoBackup,
}

/// Whether `path` is `folder` or below it, with symlinks resolved (a path
/// that can't be resolved counts as outside: then it can't be the
/// database's either).
fn is_inside(path: &Path, folder: &Path) -> bool {
    let Ok(folder) = fs::canonicalize(folder) else { return false };
    let resolved = match fs::canonicalize(path) {
        Ok(resolved) => resolved,
        // Not there yet: where it would be created.
        Err(_) => match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name),
            _ => return false,
        },
    };
    resolved.starts_with(folder)
}

/// Whether `file` is also a file in `folder` or in one of its
/// subfolders, under another name (a hard link; only a file with more
/// than one name is looked for). Unix only: elsewhere `false`.
#[cfg(unix)]
fn is_linked_into(file: &File, folder: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let target = file.metadata()?;
    if target.nlink() < 2 {
        return Ok(false);
    }
    let is_target = |metadata: &fs::Metadata| metadata.dev() == target.dev() && metadata.ino() == target.ino();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        // Not following symlinks: a link's own target is checked where it is.
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.is_dir() {
            for inner in fs::read_dir(entry.path())? {
                match inner?.metadata() {
                    Ok(metadata) if is_target(&metadata) => return Ok(true),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        } else if is_target(&metadata) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
fn is_linked_into(_file: &File, _folder: &Path) -> io::Result<bool> {
    Ok(false)
}

/// Makes an existing `file` owner-only (a new one already is). Best
/// effort: some file systems (FAT, a file portal) refuse it, and the
/// content is encrypted anyway.
#[cfg(unix)]
fn make_owner_only(file: &File) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
        log::info!("Could not make the file for the copy owner-only: {e}");
    }
}

#[cfg(not(unix))]
fn make_owner_only(_file: &File) {}

/// Writes all of `source` over `target` (the file at `destination`) and
/// syncs it; the copy must hash to `expected`. A failed copy is deleted,
/// and if `target` had content before, the error says it is lost.
fn write_copy(
    mut target: File,
    destination: &Path,
    mut source: impl Read,
    expected: FileHash,
) -> Result<(), CopyError> {
    // Unknown counts as lost: the error must not promise an earlier copy.
    let had_content = target.metadata().map_or(true, |metadata| metadata.len() > 0);
    let copied = (|| {
        target.set_len(0)?;
        target.seek(io::SeekFrom::Start(0))?;
        let hash = hash_stream(&mut source, |chunk| target.write_all(chunk))?;
        target.sync_all()?;
        Ok(hash)
    })();
    let error = match copied {
        Ok(hash) if hash == expected => return Ok(()),
        Ok(_) => CopyError::Changed,
        Err(e) => CopyError::Io(e),
    };
    drop(target);
    if let Err(e) = fs::remove_file(destination) {
        log::warn!("Could not delete a failed copy of the database: {e}");
    }
    Err(if had_content { CopyError::EarlierFileLost(Box::new(error)) } else { error })
}

/// The header of the current file (enough for its payload nonce and
/// schema version); `None` if it doesn't exist.
fn read_header(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(crypto::HEADER_BYTES as u64).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn read_current_nonce(path: &Path) -> Option<[u8; NONCE_LEN]> {
    read_header(path).ok().flatten().and_then(|header| crypto::payload_nonce(&header))
}

/// The hash of the file at `path`, read in chunks (never the whole file at
/// once); `None` if it doesn't exist.
fn hash_file(path: &Path) -> io::Result<Option<FileHash>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    hash_stream(&mut file, |_| Ok(())).map(Some)
}

/// The hash of what `source` reads to its end, in chunks, each also handed
/// to `sink` (which may fail it).
fn hash_stream(source: &mut impl Read, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<FileHash> {
    let mut hasher = Blake2s256::new();
    let mut chunk = vec![0; 64 << 10];
    loop {
        match source.read(&mut chunk) {
            Ok(0) => return Ok(hasher.finalize().into()),
            Ok(read) => {
                hasher.update(&chunk[..read]);
                sink(&chunk[..read])?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// The `number`th name for the original of a database migrated from schema
/// `version`: `<name>.v<version>.bak` first, then `<name>.v<version>-<number>.bak`
/// (from 2 on).
fn migration_backup_path(path: &Path, version: u32, number: u32) -> PathBuf {
    match number {
        0 | 1 => sibling(path, &format!(".v{version}.bak")),
        number => sibling(path, &format!(".v{version}-{number}.bak")),
    }
}

/// `path` with `suffix` appended to its file name.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// Takes the lock for the database at `path` (its directory must exist):
/// an exclusive lock on the lock file (`flock` on Linux and macOS,
/// `LockFileEx` on Windows), held until the returned file is closed.
fn lock(path: &Path) -> Result<File, DatabaseError> {
    let file = fs_atomic::open_owner_only(&sibling(path, ".lock")).map_err(|source| {
        // No directory, so no database either.
        let action = if source.kind() == io::ErrorKind::NotFound { IoAction::Read } else { IoAction::Lock };
        DatabaseError::Io { action, source }
    })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(DatabaseError::Locked),
        Err(TryLockError::Error(source)) => Err(DatabaseError::Io { action: IoAction::Lock, source }),
    }
}

pub(crate) fn create(
    path: &Path,
    password: &str,
    demo_data_until: Option<Date>,
) -> Result<UnlockedDatabase, DatabaseError> {
    create_with_kdf(path, password, demo_data_until, KdfParams::RECOMMENDED)
}

pub(crate) fn create_with_kdf(
    path: &Path,
    password: &str,
    demo_data_until: Option<Date>,
    kdf: KdfParams,
) -> Result<UnlockedDatabase, DatabaseError> {
    if password.is_empty() {
        return Err(DatabaseError::EmptyPassword);
    }
    fs_atomic::ensure_parent_dir(path).map_err(|source| DatabaseError::Io { action: IoAction::Write, source })?;
    let lock = lock(path)?;
    // Cheap early exit before the expensive key derivation; the write
    // below re-checks atomically.
    if path.exists() {
        return Err(DatabaseError::AlreadyExists(path.to_path_buf()));
    }
    if leftovers::find(path).map_err(|source| DatabaseError::Io { action: IoAction::Read, source })?.block_creating() {
        return Err(DatabaseError::LeftoversExist);
    }

    let key = DatabaseKey::create(password, kdf)?;
    let database = demo_data_until.map_or_else(Database::empty, Database::seeded);
    let sealed = crypto::seal(&key, schema::CURRENT_VERSION, &schema::encode(&database)?)?;
    write_new_atomically(path, &sealed).map_err(|source| match source.kind() {
        io::ErrorKind::AlreadyExists => DatabaseError::AlreadyExists(path.to_path_buf()),
        _ => DatabaseError::Io { action: IoAction::Write, source },
    })?;
    let file = DatabaseFile::new(path, lock, &sealed, &database, None);
    Ok(UnlockedDatabase { database, key, file, conversion: None })
}

pub(crate) fn open(path: &Path, password: &str) -> Result<UnlockedDatabase, DatabaseError> {
    open_with_minimum_kdf(path, password, KdfParams::RECOMMENDED)
}

/// Opens the database; a key block with KDF parameters below
/// `minimum_kdf` is replaced by a stronger one right away.
pub(crate) fn open_with_minimum_kdf(
    path: &Path,
    password: &str,
    minimum_kdf: KdfParams,
) -> Result<UnlockedDatabase, DatabaseError> {
    if password.is_empty() {
        return Err(DatabaseError::EmptyPassword);
    }
    let lock = lock(path)?;
    let sealed = fs::read(path).map_err(|source| DatabaseError::Io { action: IoAction::Read, source })?;

    let opened = crypto::open(password, &sealed, schema::CURRENT_VERSION, minimum_kdf)?;
    let mut database = schema::decode(opened.schema_version, &opened.plaintext)?;
    check_read_database("The database", &mut database);

    // Under the lock no write is in flight: what is left is a crash's.
    // Best effort; they are tried again at the next unlock.
    let _ = fs_atomic::remove_stale_temp_files(path, None);
    let _ = fs_atomic::remove_stale_temp_files(&sibling(path, ".bak"), None);
    for version in 1..schema::CURRENT_VERSION {
        let _ = fs_atomic::remove_stale_temp_files(&migration_backup_path(path, version, 1), None);
    }
    let _ = fs_atomic::remove_temp_files_in(&backups::dir_beside(path), backups::is_temp_file);

    let kept_original = (opened.schema_version < schema::CURRENT_VERSION)
        .then(|| keep_migration_original(path, opened.schema_version, &sealed));
    let (original, pending_original) = kept_original.unzip();
    let file = DatabaseFile::new(path, lock, &sealed, &database, pending_original.flatten());
    if opened.kdf_upgraded {
        // Persist the stronger key block now rather than with the next
        // change, which may never come. If this fails, that next save
        // writes it.
        let _ = file.save_at(&opened.key, &database, SystemTime::now(), PasswordChange::NoBackup);
    }
    let conversion = original.map(|original| Conversion { from_schema: opened.schema_version, original });
    Ok(UnlockedDatabase { database, key: opened.key, file, conversion })
}

/// Moves the leftovers of an earlier database next to the missing file at
/// `path` aside (see [`leftovers::set_aside`]), under the database's lock.
/// Refuses with [`DatabaseError::AlreadyExists`] if the database file
/// exists (another Kontofux created it meanwhile) and with
/// [`DatabaseError::Locked`] while a session has it open.
pub(crate) fn set_aside_leftovers(path: &Path, now: SystemTime) -> Result<Option<PathBuf>, DatabaseError> {
    let _lock = match lock(path) {
        // No directory: nothing left in it.
        Err(DatabaseError::Io { action: IoAction::Read, source }) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(None)
        }
        locked => locked?,
    };
    if fs::symlink_metadata(path).is_ok() {
        return Err(DatabaseError::AlreadyExists(path.to_path_buf()));
    }
    leftovers::set_aside(path, now).map_err(|source| DatabaseError::Io { action: IoAction::Write, source })
}

/// The schema version the header of the file at `path` names (see
/// [`crypto::schema_version`]); `None` if it is no database file.
pub(crate) fn peek_schema_version(path: &Path) -> io::Result<Option<u32>> {
    Ok(read_header(path)?.and_then(|header| crypto::schema_version(&header)))
}

/// Keeps the original of a database migrated from schema `from_version`
/// (just read as `sealed`, decoded fine) by linking the file, under the
/// first of its names ([`migration_backup_path`]) that is free or holds
/// these bytes already (an earlier, unfinished conversion of the same file
/// kept it). A copy with other contents (of an earlier conversion) is never
/// replaced, and never taken for this one. Returns where it is kept, and
/// the original to write there before the first save if it could not be
/// linked (no hard links, a symlink, or the file changed since it was
/// read).
fn keep_migration_original(path: &Path, from_version: u32, sealed: &[u8]) -> (PathBuf, Option<MigrationOriginal>) {
    let hash: FileHash = Blake2s256::digest(sealed).into();
    let mut number = 1;
    // Ends: the directory holds finitely many files, and a name that can't
    // be looked at ends it too.
    let target = loop {
        let target = migration_backup_path(path, from_version, number);
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() && hash_file(&target).ok().flatten() == Some(hash) => {
                return (target, None);
            }
            Ok(_) => number += 1,
            Err(_) => break target,
        }
    };
    // A crash while writing an earlier conversion's copy (only the first
    // name is cleaned up when unlocking).
    let _ = fs_atomic::remove_stale_temp_files(&target, None);
    // A hard link of a symlink would be another symlink (on Linux), not
    // the original's bytes.
    let regular = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file());
    let unchanged = regular && hash_file(path).ok().flatten() == Some(hash);
    let linked = unchanged && fs::hard_link(path, &target).and_then(|()| fs_atomic::sync_dir(parent(path)?)).is_ok();
    let pending = (!linked).then(|| MigrationOriginal { target: target.clone(), bytes: sealed.to_vec() });
    (target, pending)
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

/// A backup that decrypted with the password (or key) it was made with
/// and decoded: ready to be restored ([`crate::restore_backup`]). Holds the decrypted
/// database and its key; dropping it wipes the key.
pub struct BackupCandidate {
    id: BackupId,
    database: Database,
    key: DatabaseKey,
    /// The schema version the backup was written with.
    schema_version: u32,
}

impl fmt::Debug for BackupCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupCandidate").field("id", &self.id).finish_non_exhaustive()
    }
}

impl BackupCandidate {
    /// Which backup it is.
    pub fn id(&self) -> &BackupId {
        &self.id
    }

    /// Its database (for the summary shown before it is restored).
    pub fn database(&self) -> &Database {
        &self.database
    }

    /// The schema version the backup was written with (older ones are
    /// converted when restored, like when opened).
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// Whether it opens with another password than the database at
    /// `database_path`: than `key` (the session's), or without a session
    /// than the database file's key block (from its header; a missing or
    /// unreadable file counts as another password). The restored database
    /// then has the backup's password, and the PINs remembered with it.
    /// Reads the file's header without `key`: call it off the UI thread.
    pub fn has_other_password(&self, database_path: &Path, key: Option<&DatabaseKey>) -> bool {
        let own = self.key.key_block().as_slice();
        match key {
            Some(key) => key.key_block().as_slice() != own,
            None => {
                let header = read_header(database_path).ok().flatten();
                header.as_deref().and_then(crypto::file_key_block) != Some(own)
            }
        }
    }
}

/// How a backup is opened.
#[derive(Clone, Copy)]
pub enum BackupUnlock<'a> {
    /// With the session's key, without the password: only a backup that
    /// still has its key block ([`DatabaseError::WrongPassword`] for
    /// others).
    Key(&'a DatabaseKey),
    /// With the password it was made with (runs the key derivation).
    Password(&'a str),
}

impl fmt::Debug for BackupUnlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BackupUnlock::Key(_) => "Key",
            BackupUnlock::Password(_) => "Password",
        })
    }
}

/// Opens the backup `id` of the database at `path` and decodes it,
/// without changing anything: a backup that doesn't decrypt can't be
/// restored. Converts an older schema in memory, like opening.
pub(crate) fn open_backup(
    path: &Path,
    id: &BackupId,
    unlock: BackupUnlock<'_>,
) -> Result<BackupCandidate, DatabaseError> {
    open_backup_with_minimum_kdf(path, id, unlock, KdfParams::RECOMMENDED)
}

/// [`open_backup`]; a backup opened with a password whose key derivation
/// is cheaper than `minimum_kdf` gets a stronger key block when restored.
fn open_backup_with_minimum_kdf(
    path: &Path,
    id: &BackupId,
    unlock: BackupUnlock<'_>,
    minimum_kdf: KdfParams,
) -> Result<BackupCandidate, DatabaseError> {
    let read_error = |source| DatabaseError::Io { action: IoAction::Read, source };
    let backup_path = id.path(path).map_err(read_error)?;
    let sealed = fs::read(backup_path).map_err(read_error)?;
    let (key, schema_version, plaintext) = match unlock {
        BackupUnlock::Key(key) => {
            let (schema_version, plaintext) = crypto::open_with_key(key, &sealed, schema::CURRENT_VERSION)?;
            (key.duplicate(), schema_version, plaintext)
        }
        BackupUnlock::Password(password) => {
            if password.is_empty() {
                return Err(DatabaseError::EmptyPassword);
            }
            let opened = crypto::open(password, &sealed, schema::CURRENT_VERSION, minimum_kdf)?;
            (opened.key, opened.schema_version, opened.plaintext)
        }
    };
    let mut database = schema::decode(schema_version, &plaintext)?;
    check_read_database("The backup", &mut database);
    Ok(BackupCandidate { id: id.clone(), database, key, schema_version })
}

/// What the database file a restore replaces is, as far as the caller
/// knows: it decides how the file is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacedFile {
    /// The session that had it open just saved it: a good database, kept
    /// as a `before-restore` backup (pruned with the other "before …"
    /// ones), and restoring it undoes the restore.
    Saved,
    /// No session opened it (it is damaged, or a newer version wrote it):
    /// kept as a `set-aside` file, never deleted automatically, as it may
    /// hold the latest data.
    NotOpened,
}

/// What [`crate::restore_backup`] did besides making the backup the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// The database the restore replaced, kept as a backup
    /// (`before-restore`), to undo the restore; `None` if there was no
    /// database file, or one that was set aside ([`ReplacedFile::NotOpened`]).
    pub before_restore: Option<BackupId>,
    /// Payment orders that were not finished in the backup: their outcome
    /// is unknown now (see [`Database::settle_after_restore`]).
    pub unfinished_orders: usize,
    /// Documents the restored database refers to whose files are missing.
    pub missing_documents: usize,
}

/// Makes the verified backup `candidate` the database at `path`, under
/// the database's lock (refused with [`DatabaseError::Locked`] while a
/// session has it open): the current file is kept first, as
/// `backups/<time>-before-restore.kfxdb` (a restore can be undone by
/// restoring that) or `<time>-set-aside.kfxdb` (see [`ReplacedFile`]), the
/// documents only the replaced version may refer to are retired (dated
/// now, so they stay while that backup does), the backup's payment orders
/// that were not finished get an unknown outcome
/// ([`Database::settle_after_restore`]), then the backup's database, sealed
/// again with its own key, replaces the file atomically: there is a
/// database file at every step, and on failure the old one is untouched.
/// Returns the restored database, open, with what it did. The backup
/// itself stays.
pub(crate) fn restore(
    path: &Path,
    candidate: BackupCandidate,
    replaced: ReplacedFile,
    now: SystemTime,
) -> Result<(UnlockedDatabase, Restored), DatabaseError> {
    restore_with(path, candidate, replaced, now, |tmp, path| fs::rename(tmp, path))
}

/// [`restore`], publishing the restored file with `publish` (tests make it
/// fail).
fn restore_with(
    path: &Path,
    candidate: BackupCandidate,
    replaced_file: ReplacedFile,
    now: SystemTime,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(UnlockedDatabase, Restored), DatabaseError> {
    let lock = lock(path)?;
    let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
    let BackupCandidate { mut database, key, .. } = candidate;
    // In the file the restore publishes: no moment in which an order of
    // the backup could be sent again.
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let unfinished_orders = database.settle_after_restore(Timestamp(i64::try_from(seconds).unwrap_or(i64::MAX)));
    let sealed = crypto::seal(&key, schema::CURRENT_VERSION, &schema::encode(&database)?)?;
    let replaced = match fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata.modified().ok()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(DatabaseError::Io { action: IoAction::Read, source: e }),
    };
    let reason = match replaced_file {
        ReplacedFile::Saved => BackupReason::BeforeRestore,
        ReplacedFile::NotOpened => BackupReason::SetAside,
    };
    let kept = match replaced {
        Some(_) => Some(backups::keep(path, now, reason).map_err(write_error)?),
        None => None,
    };

    // Before publishing, as in a save: a crash afterwards only leaves
    // documents dated later than needed.
    let blobs = database.referenced_blobs();
    let store = BlobStore::beside_database(path);
    if let Err(e) = store.retire_all_but(&blobs, retire_time(now, replaced.flatten())) {
        log::warn!("Could not date the documents the replaced database may refer to: {e}");
    }
    fs_atomic::write_via_temp_file(path, &sealed, publish).map_err(write_error)?;
    if let (Some(kept), BackupReason::BeforeRestore) = (&kept, reason) {
        // Never the copy just kept: undoing the restore needs it.
        match backups::prune(path, BackupClass::BeforeChange, backups::KEEP_BEFORE_CHANGE, now, kept) {
            Ok(_) => {}
            Err(e) => log::warn!("Could not delete old backups: {e}"),
        }
    }
    let before_restore = kept
        .filter(|_| reason == BackupReason::BeforeRestore)
        .and_then(|kept| kept.file_name().and_then(|name| name.to_str()).map(str::to_owned))
        .map(BackupId::in_backups);

    let missing_documents = blobs.iter().filter(|&&id| !store.contains(id)).count();
    let file = DatabaseFile::new(path, lock, &sealed, &database, None);
    // The restored version is a backup already (and the replaced one is
    // kept above): the session's first save leaves `.bak` alone, which
    // may be the newest good copy (the restore from a damaged database).
    file.state().first_save_done = true;
    // A backup of an older schema is converted, but it stays as it is: no
    // `.v<N>.bak` of its own.
    let restored = UnlockedDatabase { database, key, file, conversion: None };
    Ok((restored, Restored { before_restore, unfinished_orders, missing_documents }))
}

pub(crate) fn change_password(
    key: &DatabaseKey,
    current_password: &str,
    new_password: &str,
) -> Result<DatabaseKey, DatabaseError> {
    change_password_with_minimum_kdf(key, current_password, new_password, KdfParams::RECOMMENDED)
}

pub(crate) fn change_password_with_minimum_kdf(
    key: &DatabaseKey,
    current_password: &str,
    new_password: &str,
    minimum_kdf: KdfParams,
) -> Result<DatabaseKey, DatabaseError> {
    if current_password.is_empty() || new_password.is_empty() {
        return Err(DatabaseError::EmptyPassword);
    }
    key.rekey(current_password, new_password, minimum_kdf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::TEST_KDF;
    use crate::error::{Corruption, FormatVersion};
    use crate::schema::tests::sample_database;
    use crate::test_util::{TempDir, DEMO_DAY};
    use crate::*;

    use crate::schema::tests::{
        fixture_path, sample_database_v1_migrated, sample_database_v2_migrated, sample_database_v3_migrated,
        sample_database_v4_migrated, sample_database_v5_migrated, v1_fixture_plaintext, FIXTURE_PASSWORD,
    };

    /// The format guard fixture: `schema::tests::sample_database()` written
    /// by `generate_current_format_fixture`.
    fn current_format_fixture() -> PathBuf {
        fixture_path(schema::CURRENT_VERSION)
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn create_test(path: &Path, password: &str) -> UnlockedDatabase {
        create_with_kdf(path, password, None, TEST_KDF).unwrap()
    }

    fn open_test(path: &Path, password: &str) -> Result<UnlockedDatabase, DatabaseError> {
        open_with_minimum_kdf(path, password, TEST_KDF)
    }

    /// Opens a copy of a file without taking its lock.
    fn open_copy(path: &Path, password: &str) -> Result<Database, DatabaseError> {
        let opened = crypto::open(password, &fs::read(path).unwrap(), schema::CURRENT_VERSION, TEST_KDF)?;
        schema::decode(opened.schema_version, &opened.plaintext)
    }

    /// `database` as opening its file gives it: the samples' payment
    /// orders were added by hand past their counter, which opening moves
    /// past them (`Database::raise_counters_behind`).
    fn as_opened(mut database: Database) -> Database {
        database.raise_counters_behind();
        database.clear_invalid_same_as();
        database
    }

    fn change_password_test(key: &DatabaseKey, current: &str, new: &str) -> Result<DatabaseKey, DatabaseError> {
        change_password_with_minimum_kdf(key, current, new, TEST_KDF)
    }

    /// `seconds` after the epoch.
    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    #[cfg(unix)]
    fn inode(path: &Path) -> u64 {
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap())
    }

    #[test]
    fn a_changed_password_takes_effect_with_the_next_save() {
        let dir = TempDir::new("storage-change-password");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "old");

        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        assert!(open_copy(&path, "old").is_ok(), "nothing written yet");
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        assert!(matches!(open_copy(&path, "old"), Err(DatabaseError::WrongPassword)));
        assert_eq!(open_copy(&path, "new").unwrap(), unlocked.database);
    }

    /// Backups are never rewritten or deleted for a password change: each
    /// opens with the password it was made with (the user deletes them),
    /// and the change itself keeps the file from before as a backup.
    #[test]
    fn a_password_change_keeps_every_backup_byte_identical() {
        let dir = TempDir::new("storage-change-password-backup");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let unlocked = create_test(&path, "old");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let before_change = fs::read(&path).unwrap();
        let backup_before = fs::read(&backup).unwrap();
        assert!(open_copy(&backup, "old").is_ok(), "the backup of the session start");

        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save_at(&new_key, &unlocked.database, at(10), PasswordChange::KeepBackup).unwrap();

        assert_eq!(fs::read(&backup).unwrap(), backup_before, "untouched");
        let kept = dir.join("backups").join("1970-01-01T000010Z-before-password-change.kfxdb");
        assert_eq!(fs::read(&kept).unwrap(), before_change, "the file from before the change");
        assert_eq!(open_copy(&kept, "old").unwrap(), unlocked.database);
        assert!(matches!(open_copy(&path, "old"), Err(DatabaseError::WrongPassword)));
        assert_eq!(open_copy(&path, "new").unwrap(), unlocked.database);

        // Later saves with the new password keep no further copy.
        unlocked.file.save_at(&new_key, &unlocked.database, at(20), PasswordChange::KeepBackup).unwrap();
        assert_eq!(fs::read_dir(dir.join("backups")).unwrap().count(), 1);
    }

    /// A password change whose save failed keeps the file from before once,
    /// however often the save is tried again.
    #[test]
    fn a_retried_password_change_keeps_one_backup() {
        let dir = TempDir::new("storage-change-password-retry");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "old");
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        let fail = |_: &Path, _: &Path| Err(io::Error::other("injected"));

        for second in 10..13 {
            let failed = unlocked.file.save_with(
                &new_key,
                &unlocked.database,
                at(second),
                PasswordChange::KeepBackup,
                hash_file,
                fail,
            );
            assert!(failed.is_err());
        }
        unlocked.file.save_at(&new_key, &unlocked.database, at(20), PasswordChange::KeepBackup).unwrap();

        let kept: Vec<_> = fs::read_dir(dir.join("backups")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(kept, ["1970-01-01T000010Z-before-password-change.kfxdb"]);
        assert_eq!(open_copy(&path, "new").unwrap(), unlocked.database);
    }

    #[test]
    fn stored_pins_survive_a_password_change() {
        let dir = TempDir::new("storage-change-password-pins");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "old");
        unlocked.database = sample_database();
        assert!(unlocked.database.bank_connections[0].pin.stored().is_some());
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        let reopened = open_copy(&path, "new").unwrap();
        assert_eq!(reopened.bank_connections, unlocked.database.bank_connections);
        assert_eq!(reopened.bank_connections[0].pin.stored().map(LoginSecret::expose), Some("12345"));
    }

    /// Forgetting a PIN changes nothing in the backups: they keep the PINs
    /// remembered when they were made, until the user deletes them.
    #[test]
    fn a_forgotten_pin_leaves_the_backups_as_they_are() {
        let dir = TempDir::new("storage-forget-pin");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "pw");
        unlocked.database = sample_database();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let unlocked = open_test(&path, "pw").unwrap();
        let mut database = unlocked.database.clone();
        unlocked.file.save(&unlocked.key, &database).unwrap();
        let backup = dir.join("db.kfxdb.bak");
        let backup_before = fs::read(&backup).unwrap();

        let id = database.bank_connections[0].id;
        database.change_pin_storage(id, PinChange::Forget);
        unlocked.file.save(&unlocked.key, &database).unwrap();

        assert_eq!(fs::read(&backup).unwrap(), backup_before);
        assert!(open_copy(&path, "pw").unwrap().bank_connections.iter().all(|c| c.pin.stored().is_none()));
        assert!(!dir.join("backups").exists(), "no password change, no backup");
    }

    /// The backup of `kind` the list finds next to the database at `path`.
    fn listed(path: &Path, kind: BackupKind) -> BackupId {
        let entries = backups::list(path, None).unwrap();
        entries.into_iter().find(|entry| entry.kind == kind).unwrap_or_else(|| panic!("a {kind:?} backup")).id
    }

    fn open_backup_test(path: &Path, id: &BackupId, password: &str) -> Result<BackupCandidate, DatabaseError> {
        open_backup_with_minimum_kdf(path, id, BackupUnlock::Password(password), TEST_KDF)
    }

    fn restore_test(
        path: &Path,
        candidate: BackupCandidate,
        replaced: ReplacedFile,
        now: SystemTime,
    ) -> (UnlockedDatabase, Restored) {
        restore_with(path, candidate, replaced, now, |tmp, path| fs::rename(tmp, path)).unwrap()
    }

    /// A damaged database (no session opened it) is set aside for good:
    /// never pruned with the "before ..." backups, and offered for no undo.
    #[test]
    fn a_damaged_database_is_replaced_by_a_backup_and_set_aside_for_good() {
        let dir = TempDir::new("storage-restore-backup");
        let path = dir.join("db.kfxdb");
        let UnlockedDatabase { mut database, key, file, .. } = create_test(&path, "pw");
        let start = database.clone();
        database.add_account("Group", "First".to_string(), AccountType::Cash, eur(1));
        file.save(&key, &database).unwrap();
        let previous = listed(&path, BackupKind::Previous);
        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        let refused = restore(&path, candidate, ReplacedFile::NotOpened, at(59));
        assert!(matches!(refused, Err(DatabaseError::Locked)), "not while open");
        drop(file);
        let mut damaged = fs::read(&path).unwrap();
        let last = damaged.len() - 1;
        damaged[last] ^= 0xff;
        fs::write(&path, &damaged).unwrap();
        assert!(matches!(open_test(&path, "pw"), Err(DatabaseError::Corrupted(_))));

        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        assert_eq!(candidate.database(), &start);
        let (restored, report) = restore_test(&path, candidate, ReplacedFile::NotOpened, at(60));

        assert_eq!(restored.database, start);
        assert_eq!(report, Restored { before_restore: None, unfinished_orders: 0, missing_documents: 0 }, "no undo");
        let kept = dir.join("backups").join("1970-01-01T000100Z-set-aside.kfxdb");
        assert_eq!(fs::read(&kept).unwrap(), damaged, "the damaged file is kept");
        for second in 61..=61 + KEEP_BEFORE_CHANGE as u64 {
            let source = BackupSource::Version { key: &restored.key, database: &restored.database };
            restored.file.back_up(BackupReason::BeforeImport, at(second), source).unwrap();
        }
        assert!(kept.is_file(), "never pruned");
        drop(restored);
        assert_eq!(open_test(&path, "pw").unwrap().database, start);
        assert!(path.with_file_name("db.kfxdb.bak").is_file(), "the backup stays");
    }

    /// The database a session saved before the restore is kept as
    /// `before-restore`, to undo the restore.
    #[test]
    fn a_saved_database_is_kept_before_the_restore_to_undo_it() {
        let dir = TempDir::new("storage-restore-saved");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let saved = fs::read(&path).unwrap();
        let previous = listed(&path, BackupKind::Previous);

        let (_, report) =
            restore_test(&path, open_backup_test(&path, &previous, "pw").unwrap(), ReplacedFile::Saved, at(60));

        let kept = "1970-01-01T000100Z-before-restore.kfxdb";
        assert_eq!(report.before_restore, Some(BackupId::in_backups(kept.into())));
        assert_eq!(fs::read(dir.join("backups").join(kept)).unwrap(), saved);
    }

    /// The first save after a restore leaves `.bak` (maybe the newest good
    /// copy) alone: the restored version is a backup already.
    #[test]
    fn the_first_save_after_a_restore_keeps_the_previous_backup() {
        let dir = TempDir::new("storage-restore-keeps-bak");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "pw");
        unlocked.file.set_backup_policy(policy(10, |_| None));
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(HOUR), PasswordChange::KeepBackup).unwrap();
        unlocked.database.add_account("Group", "Later".to_string(), AccountType::Cash, eur(1));
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(30 * HOUR), PasswordChange::KeepBackup).unwrap();
        drop(unlocked);
        let bak = fs::read(path.with_file_name("db.kfxdb.bak")).unwrap();
        let daily = listed(&path, BackupKind::Made(BackupReason::Daily));
        let (mut restored, _) =
            restore_test(&path, open_backup_test(&path, &daily, "pw").unwrap(), ReplacedFile::Saved, at(31 * HOUR));

        restored.database.add_account("Group", "After".to_string(), AccountType::Cash, eur(1));
        restored.file.save_at(&restored.key, &restored.database, at(32 * HOUR), PasswordChange::KeepBackup).unwrap();

        assert_eq!(fs::read(path.with_file_name("db.kfxdb.bak")).unwrap(), bak);
    }

    /// The backup made just now stays, also when the clock is behind the
    /// times of the other "before ..." backups: undoing the restore needs it.
    #[test]
    fn a_restore_never_prunes_the_database_it_replaced() {
        let dir = TempDir::new("storage-restore-clock-behind");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        // Five imports while the clock was two hours ahead.
        for second in 0..KEEP_BEFORE_CHANGE as u64 {
            let source = BackupSource::Version { key: &unlocked.key, database: &unlocked.database };
            unlocked.file.back_up(BackupReason::BeforeImport, at(100 * HOUR + 2 * HOUR + second), source).unwrap();
        }
        drop(unlocked);
        let previous = listed(&path, BackupKind::Previous);

        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        let (_, report) = restore_test(&path, candidate, ReplacedFile::Saved, at(100 * HOUR));

        let kept = report.before_restore.expect("kept");
        assert!(dir.join("backups").join(kept.file_name()).is_file(), "{:?}", names_in_backups(&dir));
        assert_eq!(names_in_backups(&dir).len(), KEEP_BEFORE_CHANGE);
    }

    /// A backup's unfinished payment orders get an unknown outcome in the
    /// file the restore publishes, before any session sees it.
    #[test]
    fn a_restored_file_has_no_unfinished_orders() {
        let dir = TempDir::new("storage-restore-orders");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "pw");
        let order = add_sending_order(&mut unlocked.database);
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        unlocked.file.back_up(BackupReason::Manual, at(1), BackupSource::File(unlocked.file.version())).unwrap();
        drop(unlocked);
        let manual = listed(&path, BackupKind::Made(BackupReason::Manual));

        let candidate = open_backup_test(&path, &manual, "pw").unwrap();
        let (restored, report) = restore_test(&path, candidate, ReplacedFile::Saved, at(60));
        drop(restored);

        assert_eq!(report.unfinished_orders, 1);
        let on_disk = open_copy(&path, "pw").unwrap();
        assert_eq!(on_disk.payment_order(order).map(|order| order.state().clone()), Some(PaymentOrderState::Unknown));
    }

    /// Stores a payment order that is being sent.
    fn add_sending_order(database: &mut Database) -> u64 {
        let account_id = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let draft = PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: eur(12_345),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules { today: DEMO_DAY, instant_transfers: false, dated_transfers: false };
        let order = PaymentOrder::validate_draft(&draft, rules, generate_end_to_end_reference, Timestamp(1)).unwrap();
        database.add_payment_order(order, Timestamp(1)).unwrap()
    }

    /// The database is kept before the backup replaces it, by rename: at
    /// no step is there no database file, and a failure changes nothing.
    #[test]
    fn a_failed_restore_leaves_the_database_file_in_place() {
        let dir = TempDir::new("storage-restore-fails");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let previous = listed(&path, BackupKind::Previous);
        fs::write(&path, b"damaged").unwrap();

        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        let failed = restore_with(&path, candidate, ReplacedFile::NotOpened, at(60), |_, path| {
            assert_eq!(fs::read(path).unwrap(), b"damaged", "still there while the backup is published");
            Err(io::Error::other("injected"))
        });

        assert!(matches!(failed, Err(DatabaseError::Io { action: IoAction::Write, .. })), "{failed:?}");
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
        assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp-")));
        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        drop(restore_test(&path, candidate, ReplacedFile::NotOpened, at(61)));
        assert!(open_test(&path, "pw").is_ok(), "and again");
    }

    #[test]
    fn a_missing_database_is_restored_from_a_backup_with_nothing_kept_before() {
        let dir = TempDir::new("storage-restore-missing");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        fs::remove_file(&path).unwrap();
        let previous = listed(&path, BackupKind::Previous);

        let candidate = open_backup_test(&path, &previous, "pw").unwrap();
        let (restored, report) = restore_test(&path, candidate, ReplacedFile::NotOpened, at(60));

        assert_eq!(report.before_restore, None);
        drop(restored);
        assert!(open_test(&path, "pw").is_ok());
        assert!(!dir.join("backups").exists());
    }

    #[test]
    fn a_backup_that_is_no_database_or_damaged_is_not_opened() {
        let dir = TempDir::new("storage-restore-not-a-database");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let previous = listed(&path, BackupKind::Previous);
        let backup = dir.join("db.kfxdb.bak");
        let mut damaged = fs::read(&backup).unwrap();
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&backup, &damaged).unwrap();

        let opened = open_backup_with_minimum_kdf(&path, &previous, BackupUnlock::Key(&unlocked.key), TEST_KDF);
        assert!(matches!(opened, Err(DatabaseError::Corrupted(Corruption::Payload))), "{opened:?}");
        fs::write(&backup, b"not a database").unwrap();
        assert!(matches!(open_backup_test(&path, &previous, "pw"), Err(DatabaseError::NotADatabase)));
        let elsewhere = BackupId::in_backups("../db.kfxdb".into());
        assert!(matches!(open_backup_test(&path, &elsewhere, "pw"), Err(DatabaseError::Io { .. })));
    }

    /// A backup with the session's key block opens with the key alone; one
    /// made before a password change only with its own password, and it
    /// says so.
    #[test]
    fn a_backup_opens_with_the_sessions_key_only_while_it_has_its_password() {
        let dir = TempDir::new("storage-open-backup-key");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "old");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let previous = listed(&path, BackupKind::Previous);
        let current =
            open_backup_with_minimum_kdf(&path, &previous, BackupUnlock::Key(&unlocked.key), TEST_KDF).unwrap();
        assert!(!current.has_other_password(&path, Some(&unlocked.key)));
        assert!(!current.has_other_password(&path, None), "the database file's password, while locked");

        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save_at(&new_key, &unlocked.database, at(10), PasswordChange::KeepBackup).unwrap();
        let earlier = listed(&path, BackupKind::Made(BackupReason::BeforePasswordChange));

        let with_key = open_backup_with_minimum_kdf(&path, &earlier, BackupUnlock::Key(&new_key), TEST_KDF);
        assert!(matches!(with_key, Err(DatabaseError::WrongPassword)));
        assert!(matches!(open_backup_test(&path, &earlier, "new"), Err(DatabaseError::WrongPassword)));
        let candidate = open_backup_test(&path, &earlier, "old").unwrap();
        assert!(candidate.has_other_password(&path, Some(&new_key)));
        assert!(candidate.has_other_password(&path, None), "the database file has the new one");
        assert!(current.has_other_password(&path, None));
        assert!(candidate.has_other_password(&dir.join("missing.kfxdb"), None), "no database file: not known");
    }

    /// A restore dates the documents only the replaced version may refer
    /// to (they stay while its backup does) and counts those the restored
    /// one misses; a backup of an older schema is converted.
    #[test]
    fn a_restore_retires_documents_and_converts_an_older_backup() {
        let dir = TempDir::new("storage-restore-documents");
        let path = dir.join("db.kfxdb");
        let (unlocked, _, blob) = database_with_a_document(&path);
        drop(unlocked);
        write_v1_database(&path.with_file_name("db.kfxdb.v1.bak"), "pw");
        let original = listed(&path, BackupKind::Original { schema: 1 });
        let candidate = open_backup_test(&path, &original, "pw").unwrap();
        assert_eq!(candidate.schema_version(), 1);
        let before = modified(&blob);

        let later = before + std::time::Duration::from_secs(3600);
        let (restored, report) = restore_test(&path, candidate, ReplacedFile::Saved, later);

        let mut settled = as_opened(sample_database_v1_migrated());
        let seconds = later.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(report.unfinished_orders, settled.settle_after_restore(Timestamp(seconds as i64)));
        assert_eq!(restored.database, settled);
        assert_eq!(modified(&blob), before + std::time::Duration::from_secs(3600), "retired at the restore");
        let referenced = sample_database_v1_migrated().referenced_blobs().len();
        assert_eq!(report.missing_documents, referenced, "the sample's documents were never written here");
        drop(restored);
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
    }

    /// The policy of the automatic backups, with `free` bytes of space.
    fn policy(keep: usize, free: fn(&Path) -> Option<u64>) -> BackupPolicy {
        BackupPolicy {
            automatic: true,
            interval: std::time::Duration::from_secs(20 * 3600),
            keep,
            available_space: free,
        }
    }

    fn names_in_backups(dir: &TempDir) -> Vec<String> {
        let mut names: Vec<String> = match fs::read_dir(dir.join("backups")) {
            Ok(entries) => entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }

    const HOUR: u64 = 3600;

    /// The first save after the interval links the file it replaces as the
    /// automatic backup; later saves within it make none.
    #[test]
    fn the_first_save_of_a_day_keeps_the_file_before_it_as_the_automatic_backup() {
        let dir = TempDir::new("storage-daily");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.set_backup_policy(policy(10, |_| None));
        let before = fs::read(&path).unwrap();
        let save = |seconds| {
            unlocked.file.save_at(&unlocked.key, &unlocked.database, at(seconds), PasswordChange::KeepBackup).unwrap()
        };

        assert_eq!(save(100 * HOUR).automatic_backup, Some(Ok(())));
        assert_eq!(names_in_backups(&dir), ["1970-01-05T040000Z-daily.kfxdb"]);
        assert_eq!(fs::read(dir.join("backups/1970-01-05T040000Z-daily.kfxdb")).unwrap(), before);
        assert_eq!(save(101 * HOUR).automatic_backup, None);
        assert_eq!(save(119 * HOUR).automatic_backup, None, "19 hours later");
        assert_eq!(save(120 * HOUR).automatic_backup, Some(Ok(())));
        assert_eq!(names_in_backups(&dir).len(), 2);
    }

    /// Only the newest automatic backups stay; the others are not touched.
    #[test]
    fn old_automatic_backups_are_pruned_and_nothing_else() {
        let dir = TempDir::new("storage-daily-prune");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.set_backup_policy(policy(2, |_| None));
        unlocked.file.back_up(BackupReason::Manual, at(HOUR), BackupSource::File(unlocked.file.version())).unwrap();

        for day in 1..=4 {
            unlocked
                .file
                .save_at(&unlocked.key, &unlocked.database, at(day * 24 * HOUR), PasswordChange::KeepBackup)
                .unwrap();
        }

        assert_eq!(
            names_in_backups(&dir),
            ["1970-01-01T010000Z-manual.kfxdb", "1970-01-04T000000Z-daily.kfxdb", "1970-01-05T000000Z-daily.kfxdb"]
        );
    }

    /// Without room for it the automatic backup is skipped (the save goes
    /// on) and tried again only after the interval; switched off, none.
    #[test]
    fn no_automatic_backup_without_room_or_when_switched_off() {
        let dir = TempDir::new("storage-daily-no-space");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.set_backup_policy(policy(10, |_| Some(1000)));
        let save = |seconds| {
            unlocked.file.save_at(&unlocked.key, &unlocked.database, at(seconds), PasswordChange::KeepBackup).unwrap()
        };

        assert_eq!(save(HOUR).automatic_backup, Some(Err(BackupError::NoSpace)));
        assert_eq!(save(2 * HOUR).automatic_backup, None, "not at every save");
        assert!(names_in_backups(&dir).is_empty());
        assert!(path.with_file_name("db.kfxdb.bak").is_file(), "the save itself went on");

        unlocked.file.set_backup_policy(BackupPolicy { automatic: false, ..policy(10, |_| None) });
        assert_eq!(save(100 * HOUR).automatic_backup, None);
        assert!(names_in_backups(&dir).is_empty());
    }

    /// Switched off, backups are off before a password change too; and a
    /// restore keeps only the newest five "before ..." backups like any.
    #[test]
    fn the_switch_covers_the_password_change_and_a_restore_prunes() {
        let dir = TempDir::new("storage-switch-and-restore-prune");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "old");
        unlocked.file.set_backup_policy(BackupPolicy { automatic: false, ..policy(10, |_| None) });
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save_at(&new_key, &unlocked.database, at(10), PasswordChange::KeepBackup).unwrap();
        assert!(names_in_backups(&dir).is_empty(), "{:?}", names_in_backups(&dir));

        for second in 20..25 {
            let source = BackupSource::Version { key: &new_key, database: &unlocked.database };
            unlocked.file.back_up(BackupReason::BeforeImport, at(second), source).unwrap();
        }
        drop(unlocked);
        let previous = listed(&path, BackupKind::Previous);
        let candidate = open_backup_test(&path, &previous, "old").unwrap();
        drop(restore_test(&path, candidate, ReplacedFile::Saved, at(30)));

        let names = names_in_backups(&dir);
        assert_eq!(names.len(), KEEP_BEFORE_CHANGE, "{names:?}");
        assert_eq!(names[4], "1970-01-01T000030Z-before-restore.kfxdb");
        assert_eq!(names[0], "1970-01-01T000021Z-before-import.kfxdb", "the oldest went");
    }

    /// A version not saved yet is written as a backup of its own; the
    /// newest five made before changes stay.
    #[test]
    fn a_version_is_backed_up_before_a_change_and_five_such_backups_stay() {
        let dir = TempDir::new("storage-before-change");
        let path = dir.join("db.kfxdb");
        let UnlockedDatabase { mut database, key, file, .. } = create_test(&path, "pw");
        database.add_account("Group", "Unsaved".to_string(), AccountType::Cash, eur(1));

        for second in 1..=7 {
            let source = BackupSource::Version { key: &key, database: &database };
            file.back_up(BackupReason::BeforeImport, at(second), source).unwrap();
        }

        let names = names_in_backups(&dir);
        assert_eq!(names.len(), KEEP_BEFORE_CHANGE);
        assert_eq!(names[0], "1970-01-01T000003Z-before-import.kfxdb", "the oldest went");
        let newest = dir.join("backups").join(&names[4]);
        assert_eq!(open_copy(&newest, "pw").unwrap(), database);
        assert_eq!(modified(&newest), at(7), "the time its version was taken");
    }

    /// A backup of a version taken before a change is dated when it was
    /// taken, not when it is written: a save of the change that drops a
    /// document and runs first retires it no earlier than the backup, so
    /// the document stays while the backup does.
    #[test]
    fn a_backup_written_after_the_save_of_its_change_is_dated_before_it() {
        let dir = TempDir::new("storage-backup-content-time");
        let path = dir.join("db.kfxdb");
        let (mut unlocked, attachment, blob_file) = database_with_a_document(&path);
        File::options().write(true).open(&path).unwrap().set_modified(at(1_000)).unwrap();
        let taken = unlocked.database.clone();
        unlocked.database.remove_attachment(attachment);
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(2_000), PasswordChange::KeepBackup).unwrap();

        // Written now (in 2026), long after the save "at 2000".
        let source = BackupSource::Version { key: &unlocked.key, database: &taken };
        unlocked.file.back_up(BackupReason::BeforeAccountDeletion, at(1_500), source).unwrap();

        let backup = dir.join("backups").join("1970-01-01T002500Z-before-account-deletion.kfxdb");
        assert_eq!(modified(&backup), at(1_500));
        assert!(modified(&backup) <= modified(&blob_file), "the blob is retired after the backup's content");
    }

    /// Regression: a backup of the version before a change linked the file
    /// although a save of the change had replaced it already.
    #[test]
    fn a_file_saved_over_is_not_backed_up_as_the_version_before() {
        let dir = TempDir::new("storage-back-up-saved-over");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        let before = unlocked.file.version();
        assert_eq!(unlocked.file.version(), before);
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        let made = unlocked.file.back_up(BackupReason::BeforeImport, at(1), BackupSource::File(before));

        assert_eq!(made, Err(BackupError::Changed));
        assert!(names_in_backups(&dir).is_empty());
        let now = BackupSource::File(unlocked.file.version());
        assert_eq!(unlocked.file.back_up(BackupReason::BeforeImport, at(1), now), Ok(()));
    }

    /// The file is linked only while it is what this session last wrote.
    #[test]
    fn a_file_changed_in_place_is_not_backed_up() {
        let dir = TempDir::new("storage-back-up-changed");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        write_in_place(&path, &bytes);

        let made = unlocked.file.back_up(BackupReason::Manual, at(1), BackupSource::File(unlocked.file.version()));

        assert_eq!(made, Err(BackupError::Changed));
        assert!(names_in_backups(&dir).is_empty());
    }

    #[test]
    fn the_first_save_of_a_session_keeps_the_starting_version_as_backup() {
        let dir = TempDir::new("storage-backup");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let UnlockedDatabase { mut database, key, file, .. } = create_test(&path, "pw");
        let start = database.clone();
        assert!(!backup.exists());

        database.add_account("Group", "First".to_string(), AccountType::Cash, eur(1));
        file.save(&key, &database).unwrap();
        database.add_account("Group", "Second".to_string(), AccountType::Cash, eur(2));
        file.save(&key, &database).unwrap();

        assert_eq!(open_copy(&backup, "pw").unwrap(), start);
        assert_eq!(open_copy(&path, "pw").unwrap(), database);
        drop(file);

        // The next session's first save moves the backup forward.
        let reopened = open_test(&path, "pw").unwrap();
        reopened.file.save(&reopened.key, &Database::empty()).unwrap();
        assert_eq!(open_copy(&backup, "pw").unwrap(), database);
    }

    /// A file whose bytes changed on disk while its header (and nonce)
    /// stayed (bit rot, an in-place edit) is no backup: the older `.bak`
    /// stays and no backup links it; the save itself replaces it.
    #[test]
    fn a_file_changed_in_place_replaces_no_backup() {
        let dir = TempDir::new("storage-rotten");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let good_backup = fs::read(&backup).unwrap();
        let mut unlocked = open_test(&path, "pw").unwrap();
        let mut rotten = fs::read(&path).unwrap();
        let last = rotten.len() - 1;
        rotten[last] ^= 0x01;
        write_in_place(&path, &rotten);

        unlocked.database.add_account("Group", "Later".to_string(), AccountType::Cash, eur(1));
        let new_key = change_password_test(&unlocked.key, "pw", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        assert_eq!(fs::read(&backup).unwrap(), good_backup, "not rotated");
        assert!(!dir.join("backups").exists(), "nothing linked");
        assert_eq!(open_copy(&path, "new").unwrap(), unlocked.database, "the save went on");
    }

    /// Writes `bytes` over the file at `path`, in place (what Kontofux
    /// never does).
    fn write_in_place(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        let mut file = File::options().write(true).open(path).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
    }

    fn modified(path: &Path) -> SystemTime {
        fs::metadata(path).unwrap().modified().unwrap()
    }

    /// A save that drops an attachment dates its blob first, before it
    /// publishes (also if publishing then fails), and only once.
    #[test]
    fn a_save_retires_the_blobs_it_drops_before_it_publishes() {
        let dir = TempDir::new("storage-retire");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "pw");
        let store = BlobStore::beside_database(&path);
        let blob = store.write(b"statement").unwrap();
        let blob_file = dir.join("attachments").join(format!("{}.kfxblob", blob.id.to_hex()));
        let account = unlocked.database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let statement = NewStatement {
            account_id: account,
            file_name: "statement.pdf".into(),
            media_type: "application/pdf".into(),
            info: StatementInfo::default(),
        };
        let attachment = unlocked.database.add_statement(statement, blob, Timestamp(1)).unwrap();
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(100), PasswordChange::KeepBackup).unwrap();
        // The file's own time, as if the clock had said `at(100)` then.
        File::options().write(true).open(&path).unwrap().set_modified(at(100)).unwrap();
        File::options().write(true).open(&blob_file).unwrap().set_modified(at(5)).unwrap();
        unlocked.database.remove_attachment(attachment);

        let failed = unlocked.file.save_with(
            &unlocked.key,
            &unlocked.database,
            at(200),
            PasswordChange::KeepBackup,
            hash_file,
            |_, _| {
                assert_eq!(modified(&blob_file), at(200), "retired before publishing");
                Err(io::Error::other("injected"))
            },
        );

        assert!(failed.is_err());
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(300), PasswordChange::KeepBackup).unwrap();
        assert_eq!(modified(&blob_file), at(300), "still referenced on disk until then");
        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(400), PasswordChange::KeepBackup).unwrap();
        assert_eq!(modified(&blob_file), at(300), "retired once");
    }

    /// A database with one statement, saved; the statement's attachment
    /// and its blob file.
    fn database_with_a_document(path: &Path) -> (UnlockedDatabase, u64, PathBuf) {
        let mut unlocked = create_test(path, "pw");
        let blob = BlobStore::beside_database(path).write(b"statement").unwrap();
        let blob_file = path.with_file_name("attachments").join(format!("{}.kfxblob", blob.id.to_hex()));
        let account = unlocked.database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let statement = NewStatement {
            account_id: account,
            file_name: "statement.pdf".into(),
            media_type: "application/pdf".into(),
            info: StatementInfo::default(),
        };
        let attachment = unlocked.database.add_statement(statement, blob, Timestamp(1)).unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        (unlocked, attachment, blob_file)
    }

    /// With the clock set back (a dead RTC before NTP), a blob is still
    /// retired after the content of the file the save replaces, which its
    /// backups share.
    #[test]
    fn a_clock_set_back_retires_after_the_replaced_file() {
        let dir = TempDir::new("storage-retire-clock");
        let path = dir.join("db.kfxdb");
        let (mut unlocked, attachment, blob_file) = database_with_a_document(&path);
        File::options().write(true).open(&path).unwrap().set_modified(at(1_000)).unwrap();
        unlocked.database.remove_attachment(attachment);

        unlocked.file.save_at(&unlocked.key, &unlocked.database, at(200), PasswordChange::KeepBackup).unwrap();

        assert_eq!(modified(&blob_file), at(1_001));
    }

    #[test]
    fn the_retire_time_is_now_unless_the_replaced_file_is_newer() {
        assert_eq!(retire_time(at(200), None), at(200));
        assert_eq!(retire_time(at(200), Some(at(100))), at(200));
        assert_eq!(retire_time(at(200), Some(at(199))), at(200));
        assert_eq!(retire_time(at(200), Some(at(200))), at(201));
        assert_eq!(retire_time(at(200), Some(at(500))), at(501));
    }

    /// A blob that can't be dated (another owner, a read-only file on
    /// Windows) fails no save: that would keep every later save of the
    /// session from reaching the disk. It keeps its time (logged).
    #[test]
    fn a_blob_that_cant_be_retired_fails_no_save() {
        let dir = TempDir::new("storage-retire-fails");
        let path = dir.join("db.kfxdb");
        let (mut unlocked, attachment, _) = database_with_a_document(&path);
        // Nothing can be opened below a file (on Windows: "not found").
        fs::rename(dir.join("attachments"), dir.join("moved")).unwrap();
        fs::write(dir.join("attachments"), b"no directory").unwrap();
        unlocked.database.remove_attachment(attachment);

        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(open_copy(&path, "pw").unwrap(), unlocked.database);
    }

    /// A file on disk that can't be read whole (a bad sector, a network
    /// hiccup) is no backup, but the save replaces it all the same, as
    /// does every later save of the session.
    #[test]
    fn a_file_that_cant_be_read_whole_is_no_backup_and_still_saved_over() {
        let dir = TempDir::new("storage-unreadable");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let old_backup = fs::read(&backup).unwrap();
        let mut unlocked = open_test(&path, "pw").unwrap();
        let unreadable = |_: &Path| -> io::Result<Option<FileHash>> { Err(io::Error::other("injected read error")) };
        let new_key = change_password_test(&unlocked.key, "pw", "new").unwrap();
        let rename = |tmp: &Path, path: &Path| fs::rename(tmp, path);

        for (second, name) in [(10, "First"), (20, "Second")] {
            unlocked.database.add_account("Group", name.to_string(), AccountType::Cash, eur(1));
            let saved = unlocked.file.save_with(
                &new_key,
                &unlocked.database,
                at(second),
                PasswordChange::KeepBackup,
                unreadable,
                rename,
            );
            assert!(saved.is_ok(), "{name}: {saved:?}");
            assert_eq!(open_copy(&path, "new").unwrap(), unlocked.database, "{name}");
        }

        assert_eq!(fs::read(&backup).unwrap(), old_backup, "not rotated");
        assert!(!dir.join("backups").exists(), "nothing linked");
    }

    /// The open-time KDF upgrade keeps the password: if its save fails, the
    /// next save writes the new key block and keeps no file "from before
    /// the password change".
    #[test]
    fn a_failed_kdf_upgrade_save_is_no_password_change_later() {
        let dir = TempDir::new("storage-kdf-upgrade-failed");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        // Another key block for the same password, as the upgrade makes.
        let upgraded = change_password_test(&unlocked.key, "pw", "pw").unwrap();
        let fail = |_: &Path, _: &Path| Err(io::Error::other("injected"));
        let failed =
            unlocked.file.save_with(&upgraded, &unlocked.database, at(10), PasswordChange::NoBackup, hash_file, fail);
        assert!(failed.is_err());

        unlocked.file.save_at(&upgraded, &unlocked.database, at(20), PasswordChange::KeepBackup).unwrap();

        assert!(!dir.join("backups").exists(), "no password change");
        assert_eq!(crypto::file_key_block(&fs::read(&path).unwrap()), Some(upgraded.key_block().as_slice()));
    }

    #[test]
    fn opening_removes_temp_files_of_backups_left_by_a_crash() {
        let dir = TempDir::new("storage-stale-backup-temp");
        let path = dir.join("db.kfxdb");
        drop(create_test(&path, "pw"));
        fs::create_dir(dir.join("backups")).unwrap();
        let temp = dir.join("backups").join(".1970-01-01T000000Z-before-password-change.kfxdb.tmp-1-ab");
        fs::write(&temp, b"half a copy").unwrap();
        fs::write(dir.join("backups").join("1970-01-01T000000Z-set-aside.kfxdb"), b"kept").unwrap();

        let _unlocked = open_test(&path, "pw").unwrap();

        assert!(!temp.exists());
        assert!(dir.join("backups").join("1970-01-01T000000Z-set-aside.kfxdb").exists());
    }

    #[test]
    fn a_second_session_on_the_same_file_is_refused_while_the_first_is_open() {
        let dir = TempDir::new("storage-lock");
        let path = dir.join("db.kfxdb");
        let first = create_test(&path, "pw");

        assert!(matches!(open_test(&path, "pw"), Err(DatabaseError::Locked)));
        assert!(matches!(open_test(&path, "wrong"), Err(DatabaseError::Locked)), "before any key derivation");
        assert!(matches!(create_with_kdf(&path, "pw", None, TEST_KDF), Err(DatabaseError::Locked)));

        drop(first);
        assert!(open_test(&path, "pw").is_ok());
    }

    #[test]
    fn saving_over_a_file_replaced_from_outside_is_refused() {
        let dir = TempDir::new("storage-changed-on-disk");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        // E.g. restored from a backup or delivered by a sync tool.
        let outside =
            crypto::seal(&unlocked.key, schema::CURRENT_VERSION, &schema::encode(&sample_database()).unwrap()).unwrap();
        fs::write(&path, &outside).unwrap();

        assert!(matches!(unlocked.file.save(&unlocked.key, &unlocked.database), Err(DatabaseError::ChangedOnDisk)));
        assert_eq!(fs::read(&path).unwrap(), outside);
    }

    /// "Save a Copy": the file as last written, byte for byte, owner-only
    /// where it is created; an older file there is replaced.
    #[test]
    fn a_copy_is_the_database_file_as_last_written() {
        let dir = TempDir::new("storage-copy");
        let elsewhere = TempDir::new("storage-copy-to");
        let path = dir.join("db.kfxdb");
        let mut unlocked = create_test(&path, "pw");
        unlocked.database.add_account("Group", "Mine".to_string(), AccountType::Cash, eur(0));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let copy = elsewhere.join("copy.kfxdb");
        let older = elsewhere.join("older.kfxdb");
        fs::write(&older, b"an older copy, longer than nothing").unwrap();

        unlocked.file.copy_to(&copy).unwrap();
        unlocked.file.copy_to(&older).unwrap();

        assert_eq!(fs::read(&copy).unwrap(), fs::read(&path).unwrap());
        assert_eq!(fs::read(&older).unwrap(), fs::read(&path).unwrap());
        assert_eq!(open_copy(&copy, "pw").unwrap(), unlocked.database);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&copy).unwrap().permissions()) & 0o777, 0o600);
    }

    /// Nothing in the data folder is replaced by a copy: not the database,
    /// a backup or a document.
    #[test]
    fn a_copy_is_never_made_into_the_data_folder() {
        let dir = TempDir::new("storage-copy-inside");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let before = fs::read(&path).unwrap();
        fs::create_dir(dir.join("backups")).unwrap();

        for destination in [path.clone(), dir.join("copy.kfxdb"), dir.join("backups").join("copy.kfxdb")] {
            let copied = unlocked.file.copy_to(&destination);
            assert!(matches!(copied, Err(CopyError::IntoDataFolder)), "{destination:?}: {copied:?}");
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!dir.join("copy.kfxdb").exists());
    }

    /// A file replaced from outside is not copied, and the destination is
    /// not even created.
    #[test]
    fn a_replaced_database_file_is_not_copied() {
        let dir = TempDir::new("storage-copy-replaced");
        let elsewhere = TempDir::new("storage-copy-replaced-to");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        replace_from_outside(&path, "other");

        let copied = unlocked.file.copy_to(&elsewhere.join("copy.kfxdb"));

        assert!(matches!(copied, Err(CopyError::Changed)), "{copied:?}");
        assert!(!elsewhere.join("copy.kfxdb").exists());
    }

    /// A destination that is the database file under another name (a hard
    /// link) is left as it is: truncating it would destroy the database.
    #[cfg(unix)]
    #[test]
    fn a_copy_onto_a_link_to_the_database_leaves_it_alone() {
        let dir = TempDir::new("storage-copy-link");
        let elsewhere = TempDir::new("storage-copy-link-to");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let before = fs::read(&path).unwrap();
        let link = elsewhere.join("link.kfxdb");
        fs::hard_link(&path, &link).unwrap();

        unlocked.file.copy_to(&link).unwrap();

        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(inode(&link), inode(&path));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
    }

    /// A destination outside the data folder that is another name (a hard
    /// link) of a backup or another file there is refused: the copy would
    /// write over that file.
    #[cfg(unix)]
    #[test]
    fn a_copy_onto_a_link_to_a_file_in_the_data_folder_is_refused() {
        let dir = TempDir::new("storage-copy-link-inside");
        let elsewhere = TempDir::new("storage-copy-link-inside-to");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        fs::create_dir(dir.join("backups")).unwrap();
        let inside = [dir.join("backups").join("2026-01-01T000000Z-manual.kfxdb"), dir.join("db.kfxdb.v1.bak")];

        for (n, file) in inside.iter().enumerate() {
            fs::write(file, b"an older version").unwrap();
            let link = elsewhere.join(&format!("link-{n}.kfxdb"));
            fs::hard_link(file, &link).unwrap();

            let copied = unlocked.file.copy_to(&link);

            assert!(matches!(copied, Err(CopyError::IntoDataFolder)), "{file:?}: {copied:?}");
            assert_eq!(fs::read(file).unwrap(), b"an older version");
        }
    }

    /// A failed copy is deleted; where a file was before (yesterday's
    /// copy, emptied for this one), the error says that it is gone too.
    #[test]
    fn a_failed_copy_is_deleted_and_tells_whether_an_earlier_file_is_lost() {
        /// Gives `0` bytes, then fails (a USB stick pulled out).
        struct Failing(usize);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    return Err(io::Error::other("pulled out"));
                }
                let n = buf.len().min(self.0);
                buf[..n].fill(7);
                self.0 -= n;
                Ok(n)
            }
        }
        let elsewhere = TempDir::new("storage-copy-fails");
        let earlier = elsewhere.join("earlier.kfxdb");
        let new = elsewhere.join("new.kfxdb");
        let empty = elsewhere.join("empty.kfxdb");
        fs::write(&earlier, b"yesterday's copy").unwrap();
        fs::write(&empty, b"").unwrap();
        let open = |path: &Path| fs_atomic::open_owner_only(path).unwrap();
        let hash_of = |bytes: &[u8]| hash_stream(&mut &bytes[..], |_| Ok(())).unwrap();

        let lost = write_copy(open(&earlier), &earlier, Failing(100_000), hash_of(b"the database"));
        let failed = write_copy(open(&new), &new, Failing(100_000), hash_of(b"the database"));
        let changed = write_copy(open(&empty), &empty, &b"another database"[..], hash_of(b"the database"));

        assert!(
            matches!(&lost, Err(CopyError::EarlierFileLost(cause)) if matches!(**cause, CopyError::Io(_))),
            "{lost:?}"
        );
        assert!(matches!(failed, Err(CopyError::Io(_))), "{failed:?}");
        assert!(matches!(changed, Err(CopyError::Changed)), "an empty file is no loss: {changed:?}");
        for path in [&earlier, &new, &empty] {
            assert!(!path.exists(), "{path:?}");
        }
        write_copy(open(&new), &new, &b"the database"[..], hash_of(b"the database")).unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"the database");
    }

    /// Writes a database file over `path` as another program would (with
    /// another password); returns its bytes.
    fn replace_from_outside(path: &Path, password: &str) -> Vec<u8> {
        let elsewhere = TempDir::new("storage-outside");
        let other = elsewhere.join("other.kfxdb");
        let mut unlocked = create_test(&other, password);
        unlocked.database.add_account("Group", "Outside".to_string(), AccountType::Cash, eur(0));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let bytes = fs::read(&other).unwrap();
        fs::write(path, &bytes).unwrap();
        bytes
    }

    /// "Keep My Version": the file replaced from outside goes into
    /// `backups/` byte for byte (restorable with its own password), the
    /// session's version is saved over it, and `.bak` keeps what it had.
    #[test]
    fn keeping_my_version_saves_over_the_replaced_file_and_keeps_that_as_a_backup() {
        let dir = TempDir::new("storage-keep-mine");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let mut unlocked = open_test(&path, "pw").unwrap();
        let bak = fs::read(path.with_file_name("db.kfxdb.bak")).unwrap();
        unlocked.database.add_account("Group", "Mine".to_string(), AccountType::Cash, eur(0));
        let outside = replace_from_outside(&path, "other");
        assert!(matches!(unlocked.file.save(&unlocked.key, &unlocked.database), Err(DatabaseError::ChangedOnDisk)));

        let adopted = unlocked.file.adopt_outside_version(&unlocked.database, at(1000)).unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(adopted, OutsideVersion::Kept);
        assert_eq!(names_in_backups(&dir), ["1970-01-01T001640Z-replaced.kfxdb"]);
        assert_eq!(fs::read(dir.join("backups/1970-01-01T001640Z-replaced.kfxdb")).unwrap(), outside);
        let replaced = listed(&path, BackupKind::Made(BackupReason::Replaced));
        assert!(open_backup_test(&path, &replaced, "other").is_ok(), "restorable with its own password");
        assert_eq!(open_copy(&path, "pw").unwrap(), unlocked.database);
        assert_eq!(fs::read(path.with_file_name("db.kfxdb.bak")).unwrap(), bak, "not the outside version");
    }

    /// The kept copy is what was adopted: a file replaced once more is
    /// refused again, and kept again on request.
    #[test]
    fn a_file_replaced_again_after_keeping_my_version_is_refused_again() {
        let dir = TempDir::new("storage-keep-mine-twice");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        replace_from_outside(&path, "other");
        unlocked.file.adopt_outside_version(&unlocked.database, at(1000)).unwrap();

        let again = replace_from_outside(&path, "third");

        assert!(matches!(unlocked.file.save(&unlocked.key, &unlocked.database), Err(DatabaseError::ChangedOnDisk)));
        assert_eq!(unlocked.file.adopt_outside_version(&unlocked.database, at(2000)).unwrap(), OutsideVersion::Kept);
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(names_in_backups(&dir).len(), 2);
        assert_eq!(fs::read(dir.join("backups/1970-01-01T003320Z-replaced.kfxdb")).unwrap(), again);
    }

    /// Where the replaced file is copied (no hard links), another program
    /// may still be writing it: if the file is not what was kept, nothing
    /// is adopted (the saves keep refusing), and the copy stays.
    #[test]
    fn a_file_still_being_written_while_it_is_kept_is_not_adopted() {
        let dir = TempDir::new("storage-keep-mine-moving");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        let outside = replace_from_outside(&path, "other");
        let kept = dir.join("backups").join("partial.kfxdb");
        let partial = |_: &Path| {
            fs::create_dir_all(dir.join("backups"))?;
            fs::write(&kept, &outside[..outside.len() / 2])?;
            Ok(kept.clone())
        };

        let adopted = unlocked.file.adopt_outside_version_with(&unlocked.database, at(1000), partial);

        assert!(matches!(adopted, Err(DatabaseError::ChangedOnDisk)), "{adopted:?}");
        assert!(matches!(unlocked.file.save(&unlocked.key, &unlocked.database), Err(DatabaseError::ChangedOnDisk)));
        assert_eq!(fs::read(&path).unwrap(), outside);
        assert!(kept.exists());
    }

    /// Nothing to keep when the file is the session's own or gone: no
    /// backup, and the saves go on as before.
    #[test]
    fn keeping_my_version_without_a_replaced_file_keeps_nothing() {
        let dir = TempDir::new("storage-keep-mine-nothing");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(
            unlocked.file.adopt_outside_version(&unlocked.database, at(1000)).unwrap(),
            OutsideVersion::NotReplaced
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            unlocked.file.adopt_outside_version(&unlocked.database, at(1000)).unwrap(),
            OutsideVersion::NotReplaced
        );

        assert!(names_in_backups(&dir).is_empty());
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
    }

    /// The outside version may refer to any document: every one the
    /// session's version doesn't refer to is dated, so the collection keeps
    /// it while the kept copy exists.
    #[test]
    fn keeping_my_version_dates_the_documents_only_the_outside_version_may_need() {
        let dir = TempDir::new("storage-keep-mine-blobs");
        let path = dir.join("db.kfxdb");
        let (unlocked, _, mine) = database_with_a_document(&path);
        let theirs = BlobStore::beside_database(&path).write(b"their statement").unwrap();
        let theirs = dir.join("attachments").join(format!("{}.kfxblob", theirs.id.to_hex()));
        for blob in [&mine, &theirs] {
            File::options().write(true).open(blob).unwrap().set_modified(at(5)).unwrap();
        }
        replace_from_outside(&path, "other");

        unlocked.file.adopt_outside_version(&unlocked.database, at(1000)).unwrap();

        assert_eq!(modified(&mine), at(5), "still referenced");
        let kept = fs::metadata(dir.join("backups/1970-01-01T001640Z-replaced.kfxdb")).unwrap().modified().unwrap();
        assert!(modified(&theirs) > kept, "dated after the kept copy's content");
    }

    #[test]
    fn opening_removes_leftover_temp_files_and_nothing_else() {
        let dir = TempDir::new("storage-stale-temp");
        let path = dir.join("db.kfxdb");
        drop(create_test(&path, "pw"));
        let leftovers = [".db.kfxdb.tmp-1-abcd", ".db.kfxdb.bak.tmp-2-ef01"];
        for name in leftovers {
            fs::write(dir.join(name), b"old copy").unwrap();
        }
        fs::write(dir.join("notes.txt"), b"not ours").unwrap();

        let _unlocked = open_test(&path, "pw").unwrap();

        for name in leftovers {
            assert!(!dir.join(name).exists(), "{name}");
        }
        assert!(dir.join("notes.txt").exists());
    }

    #[test]
    fn a_wrong_password_leaves_temp_files_alone() {
        let dir = TempDir::new("storage-stale-temp-wrong");
        let path = dir.join("db.kfxdb");
        drop(create_test(&path, "pw"));
        fs::write(dir.join(".db.kfxdb.tmp-1-abcd"), b"old copy").unwrap();

        assert!(open_test(&path, "wrong").is_err());

        assert!(dir.join(".db.kfxdb.tmp-1-abcd").exists());
    }

    #[test]
    fn weak_kdf_parameters_are_upgraded_on_disk_when_opening() {
        let dir = TempDir::new("storage-kdf-upgrade");
        let path = dir.join("db.kfxdb");
        let weak = KdfParams { m_cost_kib: 32, t_cost: 1, p_cost: 1 };
        drop(create_with_kdf(&path, "pw", None, weak).unwrap());
        let before = fs::read(&path).unwrap();

        let unlocked = open_test(&path, "pw").unwrap();

        let after = fs::read(&path).unwrap();
        assert_ne!(crypto::file_key_block(&before), crypto::file_key_block(&after));
        assert_eq!(crypto::file_key_block(&after), Some(unlocked.key.key_block().as_slice()));
        assert_eq!(open_copy(&path, "pw").unwrap(), unlocked.database);
        let backup = dir.join("db.kfxdb.bak");
        assert_eq!(fs::read(backup).unwrap(), before, "the session start, as for any first save");
        assert!(!dir.join("backups").exists(), "the same password: no password change");
    }

    #[test]
    fn changing_the_password_refuses_empty_and_wrong_passwords() {
        let key = DatabaseKey::create("old", TEST_KDF).unwrap();
        assert!(matches!(change_password_test(&key, "old", ""), Err(DatabaseError::EmptyPassword)));
        assert!(matches!(change_password_test(&key, "", "new"), Err(DatabaseError::EmptyPassword)));
        assert!(matches!(change_password_test(&key, "wrong", "new"), Err(DatabaseError::WrongPassword)));
    }

    #[test]
    fn the_schema_version_is_read_from_the_header_alone() {
        let dir = TempDir::new("storage-peek-schema");
        let path = dir.join("db.kfxdb");
        assert_eq!(super::peek_schema_version(&path).unwrap(), None, "no file");
        write_v1_database(&path, "pw");
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(1));
        let mut header = fs::read(&path).unwrap();
        header.truncate(crypto::HEADER_BYTES);
        fs::write(&path, &header).unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(1), "the header is enough");
        fs::write(&path, b"KFX1 too short").unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), None);
        fs::write(&path, &header[..0]).unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), None);
        fs::copy(fixture_path(2), &path).unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(2));
        fs::copy(current_format_fixture(), &path).unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
    }

    #[test]
    fn create_then_open_round_trips() {
        let dir = TempDir::new("storage-round-trip");
        let path = dir.join("test.kfxdb");

        let created = create_with_kdf(&path, "s3cr3t", Some(DEMO_DAY), TEST_KDF).unwrap();
        let expected = created.database.clone();
        drop(created);
        let opened = open_test(&path, "s3cr3t").unwrap();

        assert_eq!(opened.database, expected);
        assert!(!opened.database.transactions.is_empty());
    }

    #[test]
    fn create_without_demo_data_starts_with_just_the_category_tree() {
        let dir = TempDir::new("storage-no-demo");
        let created = create_test(&dir.join("test.kfxdb"), "s3cr3t");

        assert!(created.database.account_groups.is_empty());
        assert!(created.database.transactions.is_empty());
        assert!(!created.database.categories.is_empty());
    }

    #[test]
    fn save_with_the_cached_key_persists_changes_without_the_password() {
        let dir = TempDir::new("storage-save");
        let path = dir.join("test.kfxdb");
        let UnlockedDatabase { mut database, key, file, .. } =
            create_with_kdf(&path, "s3cr3t", Some(DEMO_DAY), TEST_KDF).unwrap();

        database.add_account("New Group", "New Account".to_string(), AccountType::Cash, eur(4_200));
        file.save(&key, &database).unwrap();
        drop(file);

        assert_eq!(open_test(&path, "s3cr3t").unwrap().database, database);
    }

    #[test]
    fn open_distinguishes_wrong_password_from_damage() {
        let dir = TempDir::new("storage-errors");
        let path = dir.join("test.kfxdb");
        drop(create_test(&path, "s3cr3t"));

        assert!(matches!(open_test(&path, "not the password"), Err(DatabaseError::WrongPassword)));

        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(open_test(&path, "s3cr3t"), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn open_reports_missing_files_as_io_errors() {
        let dir = TempDir::new("storage-missing");
        for path in [dir.join("missing.kfxdb"), dir.join("no-such-dir").join("missing.kfxdb")] {
            let error = open_test(&path, "s3cr3t").unwrap_err();
            assert!(
                matches!(
                    error,
                    DatabaseError::Io { action: IoAction::Read, ref source } if source.kind() == io::ErrorKind::NotFound
                ),
                "{error:?}"
            );
        }
    }

    #[test]
    fn open_refuses_files_from_a_newer_schema() {
        let dir = TempDir::new("storage-newer");
        let path = dir.join("test.kfxdb");
        let unlocked = create_test(&path, "s3cr3t");
        let newer = crypto::seal(&unlocked.key, schema::CURRENT_VERSION + 1, b"future").unwrap();
        fs::write(&path, newer).unwrap();
        drop(unlocked);

        assert!(matches!(
            open_test(&path, "s3cr3t"),
            Err(DatabaseError::UnsupportedVersion(FormatVersion::Schema(v))) if v == schema::CURRENT_VERSION + 1
        ));
    }

    #[test]
    fn empty_passwords_are_rejected_without_touching_the_disk() {
        let dir = TempDir::new("storage-empty-password");
        let path = dir.join("nested").join("test.kfxdb");
        assert!(matches!(create(&path, "", Some(DEMO_DAY)), Err(DatabaseError::EmptyPassword)));
        assert!(!dir.join("nested").exists());
        assert!(matches!(open(&path, ""), Err(DatabaseError::EmptyPassword)));
    }

    #[test]
    fn create_refuses_to_overwrite_an_existing_file() {
        let dir = TempDir::new("storage-no-overwrite");
        let path = dir.join("test.kfxdb");
        fs::write(&path, b"existing data").unwrap();

        assert!(matches!(
            create_with_kdf(&path, "s3cr3t", Some(DEMO_DAY), TEST_KDF),
            Err(DatabaseError::AlreadyExists(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), b"existing data");
    }

    #[test]
    fn create_refuses_while_backups_of_an_earlier_database_exist() {
        for leftover in ["db.kfxdb.bak", "backups/2026-12-01T000000Z-daily.kfxdb"] {
            let dir = TempDir::new("storage-create-leftovers");
            let path = dir.join("db.kfxdb");
            fs::create_dir(dir.join("backups")).unwrap();
            fs::write(dir.join(leftover), b"an earlier database").unwrap();

            let created = create_with_kdf(&path, "pw", None, TEST_KDF);

            assert!(matches!(created, Err(DatabaseError::LeftoversExist)), "{leftover}: {created:?}");
            assert!(!path.exists(), "{leftover}");
            assert_eq!(fs::read(dir.join(leftover)).unwrap(), b"an earlier database");
        }
    }

    /// Its collection of unused documents would delete the earlier
    /// database's.
    #[test]
    fn documents_too_keep_a_database_from_being_created() {
        let dir = TempDir::new("storage-create-documents");
        fs::create_dir(dir.join("attachments")).unwrap();
        fs::write(dir.join("attachments").join("blob.kfxblob"), b"blob").unwrap();

        let created = create_with_kdf(&dir.join("db.kfxdb"), "pw", None, TEST_KDF);

        assert!(matches!(created, Err(DatabaseError::LeftoversExist)), "{created:?}");
        assert!(!dir.join("db.kfxdb").exists());
    }

    #[test]
    fn leftovers_are_set_aside_only_while_the_database_is_missing_and_unlocked() {
        let dir = TempDir::new("storage-set-aside");
        let path = dir.join("db.kfxdb");
        let now = SystemTime::UNIX_EPOCH;
        assert_eq!(set_aside_leftovers(&dir.join("absent").join("db.kfxdb"), now).unwrap(), None);
        fs::write(dir.join("db.kfxdb.bak"), b"backup").unwrap();
        let session = lock(&path).unwrap();
        assert!(matches!(set_aside_leftovers(&path, now), Err(DatabaseError::Locked)));
        drop(session);
        fs::write(&path, b"a database appeared").unwrap();
        assert!(matches!(set_aside_leftovers(&path, now), Err(DatabaseError::AlreadyExists(_))));
        assert!(dir.join("db.kfxdb.bak").exists());
        fs::remove_file(&path).unwrap();

        let folder = set_aside_leftovers(&path, now).unwrap().expect("moved");

        assert_eq!(fs::read(folder.join("db.kfxdb.bak")).unwrap(), b"backup");
        assert!(create_with_kdf(&path, "pw", None, TEST_KDF).is_ok(), "nothing in the way any more");
    }

    #[cfg(unix)]
    #[test]
    fn create_restricts_directory_and_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("storage-permissions");
        let db_dir = dir.join("nested");
        let path = db_dir.join("test.kfxdb");

        let unlocked = create_with_kdf(&path, "s3cr3t", Some(DEMO_DAY), TEST_KDF).unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(fs::metadata(&db_dir).unwrap().permissions().mode() & 0o777, 0o700);
        for name in ["test.kfxdb", "test.kfxdb.bak", "test.kfxdb.lock"] {
            assert_eq!(fs::metadata(db_dir.join(name)).unwrap().permissions().mode() & 0o777, 0o600, "{name}");
        }
    }

    /// Writes a version 1 database (the 0.0.1 sample, cheap key
    /// derivation) to `path`; returns its bytes.
    fn write_v1_database(path: &Path, password: &str) -> Vec<u8> {
        let key = DatabaseKey::create(password, TEST_KDF).unwrap();
        let sealed = crypto::seal(&key, 1, v1_fixture_plaintext()).unwrap();
        fs::write(path, &sealed).unwrap();
        sealed
    }

    fn v1_backup(path: &Path) -> PathBuf {
        sibling(path, ".v1.bak")
    }

    #[test]
    fn a_migrated_database_keeps_its_original_as_soon_as_it_opens() {
        let dir = TempDir::new("storage-migration-backup");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");

        let unlocked = open_test(&path, "pw").unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v1_migrated()));
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original, "linked when it opened");
        #[cfg(unix)]
        assert_eq!(inode(&v1_backup(&path)), inode(&path), "a link, no copy");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original, "byte for byte");
        let saved = crypto::open("pw", &fs::read(&path).unwrap(), schema::CURRENT_VERSION, TEST_KDF).unwrap();
        assert_eq!(saved.schema_version, schema::CURRENT_VERSION);
        assert_eq!(open_copy(&path, "pw").unwrap(), unlocked.database);
        assert_eq!(open_copy(&v1_backup(&path), "pw").unwrap(), sample_database_v1_migrated());
    }

    /// Where the original could not be linked when the database opened, it
    /// is written before the first save instead.
    #[test]
    fn an_original_that_could_not_be_linked_is_written_before_the_first_save() {
        let dir = TempDir::new("storage-migration-backup-pending");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");
        let unlocked = open_test(&path, "pw").unwrap();
        // As if linking had failed.
        fs::remove_file(v1_backup(&path)).unwrap();
        unlocked.file.state.lock().unwrap().pending_original =
            Some(MigrationOriginal { target: v1_backup(&path), bytes: original.clone() });

        let new_key = change_password_test(&unlocked.key, "pw", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original, "also when the first save changes the password");
    }

    /// The file changed between being read and being linked (it can't, under
    /// the lock, but a file-sync tool or bit rot might): the bytes that were
    /// read are kept instead, written before the first save.
    #[test]
    fn an_original_that_changed_on_disk_is_not_linked() {
        let dir = TempDir::new("storage-migration-backup-changed");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");
        fs::write(&path, b"something else").unwrap();

        let (kept, pending) = keep_migration_original(&path, 1, &original);
        let pending = pending.expect("kept for the first save");

        assert_eq!((kept, &pending.target), (v1_backup(&path), &v1_backup(&path)));

        assert_eq!(pending.bytes, original);
        assert!(!v1_backup(&path).exists(), "nothing linked");
    }

    /// A database file that is a symlink (into a sync folder): its original
    /// is kept as bytes, not as a link of the symlink.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_database_keeps_its_original_as_bytes() {
        let dir = TempDir::new("storage-migration-backup-symlink");
        let real = dir.join("elsewhere.kfxdb");
        let original = write_v1_database(&real, "pw");
        let path = dir.join("db.kfxdb");
        std::os::unix::fs::symlink(&real, &path).unwrap();

        let (kept, pending) = keep_migration_original(&path, 1, &original);
        let pending = pending.expect("kept for the first save");

        assert_eq!((kept, &pending.target), (v1_backup(&path), &v1_backup(&path)));

        assert_eq!(pending.bytes, original);
        assert!(fs::symlink_metadata(v1_backup(&path)).is_err(), "no symlink as backup");
    }

    #[test]
    fn the_original_is_never_overwritten() {
        let dir = TempDir::new("storage-migration-backup-kept");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");
        let mut unlocked = open_test(&path, "pw").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        unlocked.database.add_account("Group", "Later".to_string(), AccountType::Cash, eur(1));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original, "later saves keep it");
        drop(unlocked);

        // The same version 1 file again (e.g. a backup made the database
        // again): the copy of the first migration stays.
        write_v1_database(&path, "pw");
        let unlocked = open_test(&path, "pw").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original);
    }

    /// A conversion finds the copy of an earlier one with other contents
    /// (the user went back to the older version with it, and on): the file
    /// it converts is kept under a name of its own, and named.
    #[test]
    fn a_second_conversion_of_other_contents_keeps_its_own_original() {
        let dir = TempDir::new("storage-migration-backup-second");
        let path = dir.join("db.kfxdb");
        let earlier = write_v1_database(&path, "pw");
        fs::rename(&path, v1_backup(&path)).unwrap();
        fs::write(sibling(&path, ".v1-2.bak"), b"a third copy").unwrap();
        let later = write_v1_database(&path, "pw");
        assert_ne!(earlier, later);

        let unlocked = open_test(&path, "pw").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        let kept = sibling(&path, ".v1-3.bak");
        assert_eq!(unlocked.conversion.as_ref().map(|conversion| &conversion.original), Some(&kept));
        assert_eq!(fs::read(&kept).unwrap(), later);
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), earlier, "left as it was");
        assert_eq!(fs::read(sibling(&path, ".v1-2.bak")).unwrap(), b"a third copy");
    }

    /// An unfinished conversion (no save yet) of the same file: its copy is
    /// taken, and no second one made.
    #[test]
    fn a_conversion_again_of_the_same_file_takes_its_earlier_copy() {
        let dir = TempDir::new("storage-migration-backup-same");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");
        fs::write(v1_backup(&path), b"another original").unwrap();
        fs::write(sibling(&path, ".v1-2.bak"), &original).unwrap();

        let (kept, pending) = keep_migration_original(&path, 1, &original);

        assert_eq!(kept, sibling(&path, ".v1-2.bak"));
        assert!(pending.is_none());
        assert!(!sibling(&path, ".v1-3.bak").exists());
    }

    #[test]
    fn a_database_of_the_current_schema_keeps_no_original() {
        let dir = TempDir::new("storage-no-migration-backup");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        let unlocked = open_test(&path, "pw").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert!(!v1_backup(&path).exists());
    }

    #[test]
    fn a_password_change_keeps_the_original() {
        let dir = TempDir::new("storage-migration-backup-kept-on-change");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "old");
        let unlocked = open_test(&path, "old").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);

        // A later session, no migration in it.
        let unlocked = open_test(&path, "old").unwrap();
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original);
        assert_eq!(open_copy(&v1_backup(&path), "old").unwrap(), sample_database_v1_migrated());
    }

    #[test]
    fn a_migration_whose_first_save_changes_the_password_keeps_the_original() {
        let dir = TempDir::new("storage-migration-backup-new-password");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "old");
        let unlocked = open_test(&path, "old").unwrap();
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original);
        assert_eq!(open_copy(&path, "new").unwrap(), as_opened(sample_database_v1_migrated()));
    }

    /// The released 0.0.1 file itself, through the whole open and save.
    #[test]
    fn the_version_1_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v1-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(1)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v1_migrated()));
        assert_eq!(unlocked.conversion, Some(Conversion { from_schema: 1, original: v1_backup(&path) }));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), fixture);
    }

    /// A version 2 file (Kontofux 0.0.2) through the whole open and save:
    /// its original is kept as `.v2.bak`.
    #[test]
    fn the_version_2_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v2-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(2)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v2_migrated()));
        assert_eq!(unlocked.conversion.as_ref().map(|conversion| conversion.from_schema), Some(2));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(sibling(&path, ".v2.bak")).unwrap(), fixture);
        assert!(!v1_backup(&path).exists(), "only the version it was written with");
    }

    /// A version 3 file (Kontofux 0.0.4 to 0.0.6) through the whole open and
    /// save: its original is kept as `.v3.bak`.
    #[test]
    fn the_version_3_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v3-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(3)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v3_migrated()));
        let original = sibling(&path, ".v3.bak");
        assert_eq!(unlocked.conversion, Some(Conversion { from_schema: 3, original: original.clone() }));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(&original).unwrap(), fixture);
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
    }

    /// A version 4 file (Kontofux 0.0.7) through the whole open and save:
    /// its original is kept as `.v4.bak`.
    #[test]
    fn the_version_4_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v4-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(4)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v4_migrated()));
        let original = sibling(&path, ".v4.bak");
        assert_eq!(unlocked.conversion, Some(Conversion { from_schema: 4, original: original.clone() }));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(&original).unwrap(), fixture);
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
        assert_eq!(open_copy(&path, FIXTURE_PASSWORD).unwrap(), as_opened(sample_database_v4_migrated()));
    }

    /// A version 4 file converted once before keeps that first original:
    /// another file converted at the same place gets the next free name.
    #[test]
    fn a_second_version_4_original_gets_the_next_free_name() {
        let dir = TempDir::new("storage-v4-second-original");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(4)).unwrap();
        let earlier = b"an earlier original".to_vec();
        fs::write(sibling(&path, ".v4.bak"), &earlier).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        let original = sibling(&path, ".v4-2.bak");
        assert_eq!(unlocked.conversion, Some(Conversion { from_schema: 4, original: original.clone() }));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(sibling(&path, ".v4.bak")).unwrap(), earlier);
        assert_eq!(fs::read(&original).unwrap(), fixture);
    }

    /// A version 5 file (Kontofux 0.0.8 and 0.0.9) through the whole open and
    /// save: its original is kept as `.v5.bak`.
    #[test]
    fn the_version_5_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v5-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(5)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, as_opened(sample_database_v5_migrated()));
        let original = sibling(&path, ".v5.bak");
        assert_eq!(unlocked.conversion, Some(Conversion { from_schema: 5, original: original.clone() }));
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(&original).unwrap(), fixture);
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
        assert_eq!(open_copy(&path, FIXTURE_PASSWORD).unwrap(), as_opened(sample_database_v5_migrated()));
    }

    /// The app stops after converting a version 5 file and before saving it:
    /// the file is as it was, and the next start converts it again.
    #[test]
    fn a_conversion_that_was_never_saved_changes_nothing() {
        let dir = TempDir::new("storage-v5-unsaved");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(5)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let converted = open_test(&path, FIXTURE_PASSWORD).unwrap().conversion;
        assert_eq!(fs::read(&path).unwrap(), fixture);

        let again = open_test(&path, FIXTURE_PASSWORD).unwrap();

        assert_eq!(again.conversion, converted, "the same original, not a second one");
        assert_eq!(again.database, as_opened(sample_database_v5_migrated()));
        assert!(!sibling(&path, ".v5-2.bak").exists());
    }

    /// The first save of a converted file fails: the version 5 file stays as
    /// it was, with its copy, and the next save writes the current version.
    #[test]
    fn a_failed_first_save_leaves_the_version_5_file() {
        let dir = TempDir::new("storage-v5-failed-save");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(5)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let UnlockedDatabase { database, key, file, .. } = open_test(&path, FIXTURE_PASSWORD).unwrap();
        let original = sibling(&path, ".v5.bak");

        let failed = file.save_with(&key, &database, at(60), PasswordChange::KeepBackup, hash_file, |_, _| {
            Err(io::Error::other("injected"))
        });

        assert!(matches!(failed, Err(DatabaseError::Io { action: IoAction::Write, .. })), "{failed:?}");
        assert_eq!(fs::read(&path).unwrap(), fixture);
        assert_eq!(fs::read(&original).unwrap(), fixture);
        file.save(&key, &database).unwrap();
        assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
        assert_eq!(fs::read(&original).unwrap(), fixture);
    }

    /// Backups of 0.0.8 and of this version are restored; the lists of what
    /// the bank holds are only as old as the backup.
    #[test]
    fn backups_of_versions_5_and_6_are_restored() {
        for (schema, sample) in [(5, sample_database_v5_migrated()), (6, sample_database())] {
            let dir = TempDir::new("storage-restore-version");
            let path = dir.join("db.kfxdb");
            fs::copy(fixture_path(schema), path.with_file_name("db.kfxdb.bak")).unwrap();
            let backup = listed(&path, BackupKind::Previous);
            let candidate = open_backup_test(&path, &backup, FIXTURE_PASSWORD).unwrap();
            assert_eq!(candidate.schema_version(), schema);

            let (restored, _) = restore_test(&path, candidate, ReplacedFile::NotOpened, at(60));

            let mut settled = as_opened(sample);
            settled.settle_after_restore(Timestamp(60));
            assert_eq!(restored.database, settled, "version {schema}");
            for account in settled.accounts() {
                let HeldList::Read { outdated, .. } = settled.held_standing_orders(account.id) else { continue };
                assert!(outdated, "version {schema}, account {}", account.id);
            }
            drop(restored);
            assert_eq!(super::peek_schema_version(&path).unwrap(), Some(schema::CURRENT_VERSION));
            assert_eq!(open_test(&path, FIXTURE_PASSWORD).unwrap().database, settled, "version {schema}");
        }
    }

    /// A file whose accounts circle as copies of each other (only a
    /// hand-made one) opens with those links cleared.
    #[test]
    fn opening_clears_copies_that_circle() {
        let dir = TempDir::new("storage-same-as-cycle");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        let mut database = Database::default();
        for name in ["A", "B"] {
            database.add_account("Group", name.to_string(), crate::AccountType::Cash, eur(0));
        }
        database.account_mut(1).unwrap().same_as = Some(2);
        database.account_mut(2).unwrap().same_as = Some(1);
        unlocked.file.save(&unlocked.key, &database).unwrap();
        drop(unlocked);

        let opened = open_test(&path, "pw").unwrap();

        assert!(opened.database.accounts().all(|account| account.same_as_id().is_none()));
        assert_eq!(opened.database.accounts().count(), 2);
    }

    /// Kontofux 0.0.4 to 0.0.9, which know versions up to 3, 4 or 5, name the
    /// version they can't read instead of calling the file damaged or the
    /// password wrong.
    #[test]
    fn earlier_releases_refuse_the_current_format_by_its_version() {
        let sealed = fs::read(current_format_fixture()).unwrap();
        for (known, password) in [(3, FIXTURE_PASSWORD), (4, FIXTURE_PASSWORD), (5, FIXTURE_PASSWORD), (5, "wrong")] {
            assert!(matches!(
                crypto::open(password, &sealed, known, TEST_KDF),
                Err(DatabaseError::UnsupportedVersion(FormatVersion::Schema(schema::CURRENT_VERSION)))
            ));
        }
    }

    /// A database converted from version 1 by 0.0.2 and then from version 2
    /// by this build keeps both originals.
    #[test]
    fn each_conversion_keeps_its_own_original() {
        let dir = TempDir::new("storage-migration-backups-chain");
        let path = dir.join("db.kfxdb");
        let v1_original = write_v1_database(&path, "pw");
        // What 0.0.2 left: the version 1 original and a version 2 file.
        let v2_original = crypto::seal(
            &DatabaseKey::create("pw", TEST_KDF).unwrap(),
            2,
            crate::schema::tests::v2_fixture_plaintext(),
        )
        .unwrap();
        fs::write(v1_backup(&path), &v1_original).unwrap();
        fs::write(&path, &v2_original).unwrap();

        let unlocked = open_test(&path, "pw").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(fs::read(v1_backup(&path)).unwrap(), v1_original);
        assert_eq!(fs::read(sibling(&path, ".v2.bak")).unwrap(), v2_original);
        let new_key = change_password_test(&unlocked.key, "pw", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();
        assert_eq!(fs::read(v1_backup(&path)).unwrap(), v1_original, "kept on a password change");
        assert_eq!(fs::read(sibling(&path, ".v2.bak")).unwrap(), v2_original);
    }

    /// The format guard: fails as soon as the envelope or the encoding of
    /// `crate::model` changes. See `tests/fixtures/README.md` for what to
    /// do then: the fixtures of released versions stand for users' files, so
    /// bump the version and migrate instead of editing them.
    #[test]
    fn current_format_fixture_decodes_to_the_sample() {
        let fixture = current_format_fixture();
        let sealed = fs::read(&fixture).unwrap();
        let opened = crypto::open(FIXTURE_PASSWORD, &sealed, schema::CURRENT_VERSION, KdfParams::RECOMMENDED).unwrap();
        assert!(!opened.kdf_upgraded, "written with the recommended parameters");
        assert_eq!(opened.schema_version, schema::CURRENT_VERSION);
        assert_eq!(schema::decode(opened.schema_version, &opened.plaintext).unwrap(), sample_database());
    }

    /// A database of the current schema is no conversion.
    #[test]
    fn the_current_fixture_opens_without_a_conversion() {
        let dir = TempDir::new("storage-current-fixture");
        let path = dir.join("db.kfxdb");
        fs::copy(current_format_fixture(), &path).unwrap();

        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();

        assert_eq!(unlocked.conversion, None);
        assert_eq!(create_test(&dir.join("new.kfxdb"), "pw").conversion, None);
    }

    /// The in-memory representation may change without the format
    /// changing (e.g. transactions shared between copies of the database):
    /// the format guard's payload decodes and encodes again to exactly the
    /// same bytes.
    #[test]
    fn current_format_fixture_encodes_again_to_the_same_bytes() {
        let sealed = fs::read(current_format_fixture()).unwrap();
        let opened = crypto::open(FIXTURE_PASSWORD, &sealed, schema::CURRENT_VERSION, KdfParams::RECOMMENDED).unwrap();

        let decoded = schema::decode(opened.schema_version, &opened.plaintext).unwrap();

        assert_eq!(*schema::encode(&decoded).unwrap(), *opened.plaintext);
    }

    /// Writes the format guard fixture (`tests/fixtures/db-v<CURRENT>-sample.kfxdb`)
    /// with `cargo test -p kontofux-core generate_current_format_fixture -- --ignored`.
    /// Never overwrites an existing file: delete it first, deliberately.
    /// (A plain file write, not `fs_atomic`, which would leave a lock file
    /// and a backup in the repository's fixture directory.)
    #[test]
    #[ignore]
    fn generate_current_format_fixture() {
        use std::io::Write;

        let key = DatabaseKey::create(FIXTURE_PASSWORD, KdfParams::RECOMMENDED).unwrap();
        let sealed = crypto::seal(&key, schema::CURRENT_VERSION, &schema::encode(&sample_database()).unwrap()).unwrap();
        fs::File::create_new(current_format_fixture()).unwrap().write_all(&sealed).unwrap();
    }
}
