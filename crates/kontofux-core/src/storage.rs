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
//   - `backups/`: backups with a time in their names (`backups.rs`), e.g.
//     the file before a save that changed its password
//     (`<time>-before-password-change.kfxdb`) and a damaged file a restore
//     replaced (`<time>-set-aside.kfxdb`).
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
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use blake2::{Blake2s256, Digest};

use crate::backups::{self, Reason};
use crate::crypto::{self, DatabaseKey, KdfParams, NONCE_LEN};
use crate::error::{DatabaseError, IoAction};
use crate::fs_atomic::{self, write_new_atomically};
use crate::leftovers;
use crate::schema;
use crate::{BlobId, BlobStore, Database, Date};

/// An opened database together with the key needed to save it again and
/// the file it is saved to.
#[derive(Debug)]
pub struct UnlockedDatabase {
    pub database: Database,
    pub key: DatabaseKey,
    pub file: DatabaseFile,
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
}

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
}

/// The original file of a migrated database, to be kept as
/// `<name>.v<version>.bak`.
struct MigrationOriginal {
    from_version: u32,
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
            }),
        }
    }

    /// Encrypts `database` with `key` and atomically replaces the file
    /// (see the module comment for the backups and the lock). Refuses with
    /// [`DatabaseError::ChangedOnDisk`] if the file is no longer the
    /// version this session read or last wrote.
    pub(crate) fn save(&self, key: &DatabaseKey, database: &Database) -> Result<(), DatabaseError> {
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
    ) -> Result<(), DatabaseError> {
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
    ) -> Result<(), DatabaseError> {
        let blobs = database.referenced_blobs();
        let sealed = crypto::seal(key, schema::CURRENT_VERSION, &schema::encode(database)?)?;
        let new_hash: FileHash = Blake2s256::digest(&sealed).into();
        let read_error = |source| DatabaseError::Io { action: IoAction::Read, source };
        let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);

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
        if on_disk.is_some() && (rotate || changes_password) {
            // A file that can't be read whole is no backup, but the save
            // replaces it all the same: failing would keep every later
            // save of the session from reaching the disk.
            match hash_on_disk(&self.path) {
                Ok(Some(hash)) if hash == state.hash => {
                    if changes_password {
                        // Best effort: a backup never fails a save.
                        match backups::keep(&self.path, now, Reason::BeforePasswordChange) {
                            Ok(_) => state.no_backup_for_key = Some(new_key_block.to_vec()),
                            Err(e) => log::warn!("Could not keep the database from before the password change: {e}"),
                        }
                    }
                    if rotate {
                        fs_atomic::replace_with_link_or_copy(&self.path, &sibling(&self.path, ".bak"))
                            .map_err(write_error)?;
                    }
                }
                Ok(_) => log::warn!(
                    "The database file is not what was last read or written, although its version is: not keeping it as a backup"
                ),
                Err(e) => log::warn!("Could not read the database file to keep it as a backup: {e}"),
            }
        }
        state.first_save_done = true;

        if let Some(original) = &state.pending_original {
            let target = migration_backup_path(&self.path, original.from_version);
            match write_new_atomically(&target, &original.bytes) {
                // An earlier session's copy of the same original.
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
        }
        written.map_err(write_error)?;
        Ok(())
    }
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
    let mut hasher = Blake2s256::new();
    let mut chunk = vec![0; 64 << 10];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return Ok(Some(hasher.finalize().into())),
            Ok(read) => hasher.update(&chunk[..read]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Where the original of a database migrated from schema `version` is
/// kept: `<name>.v<version>.bak`.
fn migration_backup_path(path: &Path, version: u32) -> PathBuf {
    sibling(path, &format!(".v{version}.bak"))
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
    Ok(UnlockedDatabase { database, key, file })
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
    let database = schema::decode(opened.schema_version, &opened.plaintext)?;

    // Under the lock no write is in flight: what is left is a crash's.
    // Best effort; they are tried again at the next unlock.
    let _ = fs_atomic::remove_stale_temp_files(path, None);
    let _ = fs_atomic::remove_stale_temp_files(&sibling(path, ".bak"), None);
    for version in 1..schema::CURRENT_VERSION {
        let _ = fs_atomic::remove_stale_temp_files(&migration_backup_path(path, version), None);
    }
    let _ = fs_atomic::remove_temp_files_in(&backups::dir_beside(path), backups::is_temp_file);

    let pending_original = (opened.schema_version < schema::CURRENT_VERSION)
        .then(|| keep_migration_original(path, opened.schema_version, &sealed))
        .flatten();
    let file = DatabaseFile::new(path, lock, &sealed, &database, pending_original);
    if opened.kdf_upgraded {
        // Persist the stronger key block now rather than with the next
        // change, which may never come. If this fails, that next save
        // writes it.
        let _ = file.save_at(&opened.key, &database, SystemTime::now(), PasswordChange::NoBackup);
    }
    Ok(UnlockedDatabase { database, key: opened.key, file })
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
/// (just read as `sealed`, decoded fine) as `<name>.v<from_version>.bak`
/// by linking the file, unless such a file exists (an earlier migration of
/// the same file kept it). Returns the original to write before the first
/// save if it could not be linked (no hard links, a symlink, or the file
/// changed since it was read).
fn keep_migration_original(path: &Path, from_version: u32, sealed: &[u8]) -> Option<MigrationOriginal> {
    let target = migration_backup_path(path, from_version);
    // A hard link of a symlink would be another symlink (on Linux), not
    // the original's bytes.
    let regular = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file());
    let unchanged = regular && hash_file(path).ok().flatten() == Some(Blake2s256::digest(sealed).into());
    let linked = unchanged && fs::hard_link(path, &target).and_then(|()| fs_atomic::sync_dir(parent(path)?)).is_ok();
    let exists = fs::symlink_metadata(&target).is_ok();
    (!linked && !exists).then(|| MigrationOriginal { from_version, bytes: sealed.to_vec() })
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Whether the database at `path` has a backup (see the module comment).
pub(crate) fn backup_exists(path: &Path) -> bool {
    sibling(path, ".bak").is_file()
}

/// Makes the backup the database again, for a database file that is
/// damaged (or missing): the damaged file is kept first, as
/// `backups/<time>-set-aside.kfxdb`, never deleted, then a copy of the
/// backup replaces it atomically, so there is a database file at every
/// step; the backup itself stays. Refuses with [`DatabaseError::Locked`]
/// while a session has the database open, and with
/// [`DatabaseError::NotADatabase`] if the backup is no Kontofux file.
/// Returns where the damaged file was put, if there was one.
pub(crate) fn restore_backup(path: &Path) -> Result<Option<PathBuf>, DatabaseError> {
    restore_backup_with(path, SystemTime::now(), |tmp, path| fs::rename(tmp, path))
}

/// [`restore_backup`] at `now`, publishing the restored file with
/// `publish` (tests make it fail).
fn restore_backup_with(
    path: &Path,
    now: SystemTime,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<Option<PathBuf>, DatabaseError> {
    let _lock = lock(path)?;
    let backup =
        fs::read(sibling(path, ".bak")).map_err(|source| DatabaseError::Io { action: IoAction::Read, source })?;
    if crypto::payload_nonce(&backup).is_none() {
        return Err(DatabaseError::NotADatabase);
    }
    let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
    let set_aside = match fs::symlink_metadata(path) {
        Ok(_) => Some(backups::keep(path, now, Reason::SetAside).map_err(write_error)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(DatabaseError::Io { action: IoAction::Read, source: e }),
    };
    fs_atomic::write_via_temp_file(path, &backup, publish).map_err(write_error)?;
    Ok(set_aside)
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
        fixture_path, sample_database_v1_migrated, sample_database_v2_migrated, v1_fixture_plaintext, FIXTURE_PASSWORD,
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

    #[test]
    fn a_damaged_database_can_be_replaced_by_its_backup_and_is_kept_aside() {
        let dir = TempDir::new("storage-restore-backup");
        let path = dir.join("db.kfxdb");
        let UnlockedDatabase { mut database, key, file } = create_test(&path, "pw");
        let start = database.clone();
        database.add_account("Group", "First".to_string(), AccountType::Cash, eur(1));
        file.save(&key, &database).unwrap();
        assert!(backup_exists(&path));
        assert!(matches!(restore_backup(&path), Err(DatabaseError::Locked)), "not while a session has it open");
        drop(file);
        let mut damaged = fs::read(&path).unwrap();
        let last = damaged.len() - 1;
        damaged[last] ^= 0xff;
        fs::write(&path, &damaged).unwrap();
        assert!(matches!(open_test(&path, "pw"), Err(DatabaseError::Corrupted(_))));

        let set_aside = restore_backup_with(&path, at(60), |tmp, path| fs::rename(tmp, path)).unwrap();

        let kept = dir.join("backups").join("1970-01-01T000100Z-set-aside.kfxdb");
        assert_eq!(set_aside, Some(kept.clone()));
        assert_eq!(fs::read(&kept).unwrap(), damaged, "the damaged file is kept");
        assert_eq!(open_test(&path, "pw").unwrap().database, start);
        assert!(backup_exists(&path), "the backup stays");
    }

    /// The damaged file is kept before the backup replaces it, by rename:
    /// at no step is there no database file, and a failure changes nothing.
    #[test]
    fn a_failed_restore_leaves_the_database_file_in_place() {
        let dir = TempDir::new("storage-restore-fails");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        fs::write(&path, b"damaged").unwrap();

        let failed = restore_backup_with(&path, at(60), |_, path| {
            assert_eq!(fs::read(path).unwrap(), b"damaged", "still there while the backup is published");
            Err(io::Error::other("injected"))
        });

        assert!(matches!(failed, Err(DatabaseError::Io { action: IoAction::Write, .. })), "{failed:?}");
        assert_eq!(fs::read(&path).unwrap(), b"damaged");
        assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp-")));
        assert!(restore_backup_with(&path, at(61), |tmp, path| fs::rename(tmp, path)).is_ok(), "and again");
        assert!(open_test(&path, "pw").is_ok());
    }

    #[test]
    fn a_missing_database_is_restored_from_its_backup_with_nothing_set_aside() {
        let dir = TempDir::new("storage-restore-missing");
        let path = dir.join("db.kfxdb");
        let unlocked = create_test(&path, "pw");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);
        fs::remove_file(&path).unwrap();

        assert_eq!(restore_backup(&path).unwrap(), None);

        assert!(open_test(&path, "pw").is_ok());
        assert!(!dir.join("backups").exists());
    }

    #[test]
    fn restoring_refuses_a_backup_that_is_no_database() {
        let dir = TempDir::new("storage-restore-not-a-database");
        let path = dir.join("db.kfxdb");
        fs::write(&path, b"damaged").unwrap();
        fs::write(dir.join("db.kfxdb.bak"), b"not a database either").unwrap();

        assert!(matches!(restore_backup(&path), Err(DatabaseError::NotADatabase)));
        assert_eq!(fs::read(&path).unwrap(), b"damaged", "nothing changed");
    }

    #[test]
    fn the_first_save_of_a_session_keeps_the_starting_version_as_backup() {
        let dir = TempDir::new("storage-backup");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let UnlockedDatabase { mut database, key, file } = create_test(&path, "pw");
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
        let UnlockedDatabase { mut database, key, file } =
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
        assert_eq!(unlocked.database, sample_database_v1_migrated());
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
            Some(MigrationOriginal { from_version: 1, bytes: original.clone() });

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

        let pending = keep_migration_original(&path, 1, &original).expect("kept for the first save");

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

        let pending = keep_migration_original(&path, 1, &original).expect("kept for the first save");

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
        assert_eq!(open_copy(&path, "new").unwrap(), sample_database_v1_migrated());
    }

    /// The released 0.0.1 file itself, through the whole open and save.
    #[test]
    fn the_version_1_fixture_opens_and_its_first_save_keeps_it() {
        let dir = TempDir::new("storage-v1-fixture");
        let path = dir.join("db.kfxdb");
        let fixture = fs::read(fixture_path(1)).unwrap();
        fs::write(&path, &fixture).unwrap();
        let unlocked = open_test(&path, FIXTURE_PASSWORD).unwrap();
        assert_eq!(unlocked.database, sample_database_v1_migrated());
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
        assert_eq!(unlocked.database, sample_database_v2_migrated());
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert_eq!(fs::read(sibling(&path, ".v2.bak")).unwrap(), fixture);
        assert!(!v1_backup(&path).exists(), "only the version it was written with");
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
    /// do then: the fixtures of released versions, the current one
    /// included, stand for users' files (0.0.1's, 0.0.2's, 0.0.4's), so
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
