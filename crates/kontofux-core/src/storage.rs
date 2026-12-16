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
// Files next to `database.kfxdb`:
//   - `database.kfxdb.lock`: locked (`File::try_lock`) for as long as a session has the
//     database open, so a second Kontofux process gets `Locked` instead of
//     overwriting the first one's changes. Never deleted (deleting a lock
//     file races with whoever opens it next).
//   - `database.kfxdb.bak`: the previous generation. The first save of a
//     session moves the version the session started from there, so a
//     damaged file or a bad change costs at most one session. A backup must
//     never keep alive what the user revoked: when a save changes the key
//     (password change, stronger KDF parameters) or the remembered PINs, the
//     backup is deleted *before* the new file is published and replaced by
//     a copy of it afterwards. A crash in between leaves no backup, never a
//     stale one. The database file itself is replaced atomically, so it
//     always opens with either the old or the new password.
//   - `database.kfxdb.v<N>.bak`: the original file of a database written by
//     an older schema version N (`.v1.bak`, `.v2.bak`), copied byte for byte
//     before the first save of the migrated database. Never overwritten (a
//     later migration of the same file keeps the first copy), and kept
//     until a save changes the secrets: like the backup above, it must not
//     keep alive what the user revoked, so it is deleted with it.
//   - `.database.kfxdb.tmp-*` (and `.database.kfxdb.bak.tmp-*`,
//     `.database.kfxdb.v<N>.bak.tmp-*`): temp files
//     of writes in flight; leftovers of a crash are complete old copies and
//     are deleted when the database is next opened (under the lock, so no
//     write can be in flight).

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use blake2::{Blake2s256, Digest};

use crate::crypto::{self, DatabaseKey, KdfParams, NONCE_LEN};
use crate::error::{DatabaseError, IoAction};
use crate::fs_atomic::{self, write_atomically, write_new_atomically};
use crate::leftovers;
use crate::schema;
use crate::{Database, Date};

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
/// overwriting a file replaced from outside and to manage the backup.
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

/// Identifies the secrets one written version of the database holds: its
/// key block (password and KDF parameters) and the remembered bank PINs.
/// Only ever kept in memory.
type SecretsTag = [u8; 32];

struct FileState {
    /// Payload nonce of the file as this session last read or wrote it;
    /// changes with every save, so a different one on disk means someone
    /// else wrote the file.
    payload_nonce: Option<[u8; NONCE_LEN]>,
    /// The secrets of the version on disk.
    on_disk: SecretsTag,
    /// The secrets of the backup, once this session has written it.
    backup: Option<SecretsTag>,
    /// The original file of a database this session migrated from an
    /// older schema, until its copy is written (see the module comment).
    pending_migration_backup: Option<MigrationBackup>,
}

/// The original file of a migrated database, to be kept as
/// `<name>.v<version>.bak`.
struct MigrationBackup {
    from_version: u32,
    original: Vec<u8>,
    /// The secrets of the original: once they change, it isn't kept.
    secrets: SecretsTag,
}

/// What a save does with the backup before publishing the new version.
enum BackupStep {
    /// The backup already holds this session's start or the same secrets.
    Keep,
    /// First save of the session: the version on disk becomes the backup.
    Rotate(Vec<u8>),
    /// The secrets change: delete the backup now, copy the new version
    /// there once it is published.
    Replace,
}

impl DatabaseFile {
    /// `migrated_from`: the schema version `sealed` was written with, if
    /// older than the current one.
    fn new(path: &Path, lock: File, sealed: &[u8], on_disk: SecretsTag, migrated_from: Option<u32>) -> Self {
        let pending_migration_backup = migrated_from.map(|from_version| MigrationBackup {
            from_version,
            original: sealed.to_vec(),
            secrets: on_disk,
        });
        DatabaseFile {
            path: path.to_path_buf(),
            _lock: lock,
            state: Mutex::new(FileState {
                payload_nonce: crypto::payload_nonce(sealed),
                on_disk,
                backup: None,
                pending_migration_backup,
            }),
        }
    }

    /// Encrypts `database` with `key` and atomically replaces the file
    /// (see the module comment for the backup and the lock). Refuses with
    /// [`DatabaseError::ChangedOnDisk`] if the file is no longer the
    /// version this session read or last wrote.
    pub(crate) fn save(&self, key: &DatabaseKey, database: &Database) -> Result<(), DatabaseError> {
        let sealed = crypto::seal(key, schema::CURRENT_VERSION, &schema::encode(database)?)?;
        let tag = secrets_tag(key.key_block(), database);
        let backup_path = sibling(&self.path, ".bak");
        let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);

        let first_save_same_secrets = state.backup.is_none() && state.on_disk == tag;
        let current = read_current(&self.path, first_save_same_secrets)
            .map_err(|source| DatabaseError::Io { action: IoAction::Read, source })?;
        if let Some(current) = &current {
            if crypto::payload_nonce(current) != state.payload_nonce {
                return Err(DatabaseError::ChangedOnDisk);
            }
        }
        let step = match current {
            _ if state.backup == Some(tag) => BackupStep::Keep,
            Some(current) if first_save_same_secrets => BackupStep::Rotate(current),
            _ => BackupStep::Replace,
        };

        match &step {
            BackupStep::Replace => {
                // The originals of migrated databases hold the old secrets
                // as well.
                for version in 1..schema::CURRENT_VERSION {
                    fs_atomic::remove_durably(&migration_backup_path(&self.path, version)).map_err(write_error)?;
                }
                state.pending_migration_backup = None;
            }
            BackupStep::Keep | BackupStep::Rotate(_) => {
                if let Some(pending) = &state.pending_migration_backup {
                    if pending.secrets == tag {
                        let target = migration_backup_path(&self.path, pending.from_version);
                        match write_new_atomically(&target, &pending.original) {
                            Ok(()) => {}
                            // An earlier session's copy of the same original.
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(e) => return Err(write_error(e)),
                        }
                    }
                    state.pending_migration_backup = None;
                }
            }
        }

        match step {
            BackupStep::Keep => {}
            BackupStep::Rotate(current) => {
                write_atomically(&backup_path, &current).map_err(write_error)?;
                state.backup = Some(state.on_disk);
            }
            BackupStep::Replace => {
                // Durably, before the new version is published: a power
                // loss must not keep the old backup next to the new file.
                fs_atomic::remove_durably(&backup_path).map_err(write_error)?;
                state.backup = None;
            }
        }

        let written = write_atomically(&self.path, &sealed);
        let new_nonce = crypto::payload_nonce(&sealed);
        // An error after the rename (directory fsync) still published it.
        if written.is_ok() || read_current_nonce(&self.path) == new_nonce {
            state.payload_nonce = new_nonce;
            state.on_disk = tag;
        }
        written.map_err(write_error)?;

        if state.backup.is_none() && write_atomically(&backup_path, &sealed).is_ok() {
            // Best effort: without it the next save makes the backup.
            state.backup = Some(tag);
        }
        Ok(())
    }
}

/// The current file: complete if `whole`, else just enough for its payload
/// nonce. `None` if it doesn't exist.
fn read_current(path: &Path, whole: bool) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    if whole {
        let mut file = file;
        file.read_to_end(&mut bytes)?;
    } else {
        file.take(crypto::HEADER_BYTES as u64).read_to_end(&mut bytes)?;
    }
    Ok(Some(bytes))
}

fn read_current_nonce(path: &Path) -> Option<[u8; NONCE_LEN]> {
    read_current(path, false).ok().flatten().and_then(|header| crypto::payload_nonce(&header))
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

fn secrets_tag(key_block: &[u8], database: &Database) -> SecretsTag {
    let mut hasher = Blake2s256::new();
    hasher.update(key_block);
    for connection in &database.bank_connections {
        if let Some(pin) = connection.pin.stored() {
            let pin = pin.expose().as_bytes();
            hasher.update(connection.id.to_le_bytes());
            hasher.update((pin.len() as u64).to_le_bytes());
            hasher.update(pin);
        }
    }
    hasher.finalize().into()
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
    let file = DatabaseFile::new(path, lock, &sealed, secrets_tag(key.key_block(), &database), None);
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

    let on_disk = secrets_tag(crypto::file_key_block(&sealed).unwrap_or_default(), &database);
    let migrated_from = (opened.schema_version < schema::CURRENT_VERSION).then_some(opened.schema_version);
    let file = DatabaseFile::new(path, lock, &sealed, on_disk, migrated_from);
    if opened.kdf_upgraded {
        // Persist the stronger key block now rather than with the next
        // change, which may never come. If this fails, that next save
        // writes it.
        let _ = file.save(&opened.key, &database);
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
    Ok(read_current(path, false)?.and_then(|header| crypto::schema_version(&header)))
}

/// Whether the database at `path` has a backup (see the module comment).
pub(crate) fn backup_exists(path: &Path) -> bool {
    sibling(path, ".bak").is_file()
}

/// Makes the backup the database again, for a database file that is
/// damaged: the damaged file is kept next to it as `<name>.damaged` (or
/// `.damaged-2`, ... if that exists), never deleted, and a copy of the
/// backup takes its place; the backup itself stays. Refuses with
/// [`DatabaseError::Locked`] while a session has the database open, and
/// with [`DatabaseError::NotADatabase`] if the backup is no Kontofux file.
/// Returns where the damaged file was put, if there was one.
pub(crate) fn restore_backup(path: &Path) -> Result<Option<PathBuf>, DatabaseError> {
    let _lock = lock(path)?;
    let backup =
        fs::read(sibling(path, ".bak")).map_err(|source| DatabaseError::Io { action: IoAction::Read, source })?;
    if crypto::payload_nonce(&backup).is_none() {
        return Err(DatabaseError::NotADatabase);
    }
    let write_error = |source| DatabaseError::Io { action: IoAction::Write, source };
    let set_aside = if path.exists() {
        let target = (1..=1000)
            .map(|n| if n == 1 { sibling(path, ".damaged") } else { sibling(path, &format!(".damaged-{n}")) })
            .find(|candidate| !candidate.exists())
            .ok_or_else(|| write_error(io::Error::from(io::ErrorKind::AlreadyExists)))?;
        fs::rename(path, &target).map_err(write_error)?;
        Some(target)
    } else {
        None
    };
    // Also makes the rename above durable (same directory).
    write_new_atomically(path, &backup).map_err(write_error)?;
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

    #[test]
    fn after_a_password_change_the_old_password_opens_no_copy_the_app_keeps() {
        let dir = TempDir::new("storage-change-password-backup");
        let path = dir.join("db.kfxdb");
        let backup = dir.join("db.kfxdb.bak");
        let unlocked = create_test(&path, "old");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert!(open_copy(&backup, "old").is_ok(), "the backup of the session start");

        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();

        for file in [&path, &backup] {
            assert!(matches!(open_copy(file, "old"), Err(DatabaseError::WrongPassword)), "{}", file.display());
            assert_eq!(open_copy(file, "new").unwrap(), unlocked.database);
        }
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

    #[test]
    fn a_forgotten_pin_does_not_survive_in_the_backup() {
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
        assert!(open_copy(&backup, "pw").unwrap().bank_connections[0].pin.stored().is_some());

        let id = database.bank_connections[0].id;
        database.change_pin_storage(id, PinChange::Forget);
        unlocked.file.save(&unlocked.key, &database).unwrap();

        for file in [&path, &backup] {
            let copy = open_copy(file, "pw").unwrap();
            assert!(copy.bank_connections.iter().all(|c| c.pin.stored().is_none()), "{}", file.display());
        }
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

        let set_aside = restore_backup(&path).unwrap();

        assert_eq!(set_aside, Some(dir.join("db.kfxdb.damaged")));
        assert_eq!(fs::read(dir.join("db.kfxdb.damaged")).unwrap(), damaged, "the damaged file is kept");
        assert_eq!(open_test(&path, "pw").unwrap().database, start);
        assert!(backup_exists(&path), "the backup stays");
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
        assert_eq!(crypto::file_key_block(&fs::read(backup).unwrap()), crypto::file_key_block(&after));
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

    #[test]
    fn documents_alone_do_not_keep_a_database_from_being_created() {
        let dir = TempDir::new("storage-create-documents");
        fs::create_dir(dir.join("attachments")).unwrap();
        fs::write(dir.join("attachments").join("blob.kfxblob"), b"blob").unwrap();

        assert!(create_with_kdf(&dir.join("db.kfxdb"), "pw", None, TEST_KDF).is_ok());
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
    fn a_migrated_database_keeps_its_original_before_the_first_save() {
        let dir = TempDir::new("storage-migration-backup");
        let path = dir.join("db.kfxdb");
        let original = write_v1_database(&path, "pw");

        let unlocked = open_test(&path, "pw").unwrap();
        assert_eq!(unlocked.database, sample_database_v1_migrated());
        assert!(!v1_backup(&path).exists(), "only a save writes it");
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();

        assert_eq!(fs::read(v1_backup(&path)).unwrap(), original, "byte for byte");
        let saved = crypto::open("pw", &fs::read(&path).unwrap(), schema::CURRENT_VERSION, TEST_KDF).unwrap();
        assert_eq!(saved.schema_version, schema::CURRENT_VERSION);
        assert_eq!(open_copy(&path, "pw").unwrap(), unlocked.database);
        assert_eq!(open_copy(&v1_backup(&path), "pw").unwrap(), sample_database_v1_migrated());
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
    fn a_password_change_deletes_the_original_with_the_old_secrets() {
        let dir = TempDir::new("storage-migration-backup-revoked");
        let path = dir.join("db.kfxdb");
        write_v1_database(&path, "old");
        let unlocked = open_test(&path, "old").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        drop(unlocked);

        // A later session, no migration in it.
        let unlocked = open_test(&path, "old").unwrap();
        unlocked.file.save(&unlocked.key, &unlocked.database).unwrap();
        assert!(v1_backup(&path).exists(), "the same secrets keep it");
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();
        assert!(!v1_backup(&path).exists());
        assert!(!sibling(&path, ".bak").exists() || open_copy(&sibling(&path, ".bak"), "old").is_err());
    }

    #[test]
    fn a_migration_whose_first_save_changes_the_password_keeps_no_original() {
        let dir = TempDir::new("storage-migration-backup-new-password");
        let path = dir.join("db.kfxdb");
        write_v1_database(&path, "old");
        let unlocked = open_test(&path, "old").unwrap();
        let new_key = change_password_test(&unlocked.key, "old", "new").unwrap();
        unlocked.file.save(&new_key, &unlocked.database).unwrap();
        assert!(!v1_backup(&path).exists());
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
        assert!(!v1_backup(&path).exists() && !sibling(&path, ".v2.bak").exists(), "both hold the old secrets");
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
