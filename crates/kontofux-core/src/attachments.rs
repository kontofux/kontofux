/* attachments.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Encrypted attachments (e.g. electronic bank statements).
//!
//! The database holds only an [`Attachment`]'s metadata and key; the
//! document itself is a separate *blob* file
//! `<app data dir>/attachments/<id>.kfxblob`, encrypted with its own random
//! key (`crypto::seal_blob`: own magic, AAD bound to the blob's random id).
//! Separate files keep every save small — the database is rewritten as a
//! whole on each change, and years of PDF statements would otherwise be
//! re-encrypted and rewritten every time. Per-blob keys kept in the
//! database let a password change replace the database's data key without
//! touching any blob.
//!
//! - Blobs are written atomically and never overwritten (`fs_atomic`), so
//!   a crash leaves at most an unreferenced blob or a temp file.
//! - Reading checks the AEAD tag, then the plaintext's size and BLAKE2s-256
//!   hash against the metadata ([`BlobStore::read`]).
//! - Unreferenced blobs (a crash before the database was saved, removed
//!   attachments) are deleted by [`BlobStore::collect_garbage`] once they
//!   are old enough that they can't belong to a statement being stored
//!   right now, or to a database file that is older than the blobs, and
//!   older than every backup of the database (which may still refer to
//!   them).
//! - A blob's modification time is the time it was written or, once a
//!   save dropped it from the database, the time of that save: the save
//!   *retires* it ([`BlobStore::retire`]) before it publishes the new
//!   version. A backup's modification time is the time of its content, so
//!   a blob retired after the oldest backup was made may still be needed by
//!   it, and stays.
//! - Kontofux before 0.0.6 did not retire blobs: a blob it dropped still has
//!   the time it was written, and may look older than a backup that refers
//!   to it. So the first collection in a directory without the marker file
//!   [`DATED_MARKER`] deletes nothing that is not a temp file: it retires
//!   every blob it would have deleted instead, then writes the marker. Older
//!   versions ignore the marker (it is not named like a blob).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use blake2::{Blake2s256, Digest};
use zeroize::Zeroizing;

use crate::crypto::{self, BlobCryptoError, BlobKey, BLOB_OVERHEAD};
use crate::{fs_atomic, Attachment, AttachmentKind, BlobId, Database, StatementInfo, Timestamp};

/// Largest attachment accepted, in bytes.
pub const MAX_ATTACHMENT_LEN: usize = 64 << 20;

/// File name extension of blob files.
const BLOB_EXTENSION: &str = "kfxblob";

/// An unreferenced blob younger than this is kept: it may belong to a
/// statement being stored right now, or the database file may be older
/// than the attachments directory (restored from a backup on its own, or
/// delivered late by a file-sync tool) and still come to refer to it.
pub const UNREFERENCED_BLOB_GRACE: Duration = Duration::from_secs(7 * 24 * 3600);

/// A temp file of a blob write younger than this may still be in flight.
const TEMP_FILE_GRACE: Duration = Duration::from_secs(24 * 3600);

/// The file in the blob directory that says its unreferenced blobs are
/// dated by when a save dropped them (see the module documentation).
pub(crate) const DATED_MARKER: &str = ".dated";

/// BLAKE2s-256 of `data`, as stored in [`Attachment::content_hash`].
pub fn content_hash(data: &[u8]) -> [u8; 32] {
    Blake2s256::digest(data).into()
}

/// Why a blob could not be stored or read.
#[derive(Debug)]
pub enum BlobError {
    Io(io::Error),
    /// The blob file doesn't exist.
    Missing,
    /// The file is damaged, belongs to another database or id, or its
    /// content doesn't match the attachment's size and hash.
    Corrupted,
    /// Larger than [`MAX_ATTACHMENT_LEN`].
    TooLarge,
    /// The system's random number generator failed.
    Randomness,
    /// Encryption failed (not expected to happen).
    Encryption,
}

impl fmt::Display for BlobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlobError::Io(e) => write!(f, "attachment file error: {e}"),
            BlobError::Missing => f.write_str("the attachment file is missing"),
            BlobError::Corrupted => f.write_str("the attachment file is damaged"),
            BlobError::TooLarge => f.write_str("the attachment is too large"),
            BlobError::Randomness => f.write_str("no random numbers available"),
            BlobError::Encryption => f.write_str("encrypting the attachment failed"),
        }
    }
}

impl std::error::Error for BlobError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BlobError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<BlobCryptoError> for BlobError {
    fn from(error: BlobCryptoError) -> Self {
        match error {
            BlobCryptoError::Format | BlobCryptoError::Authentication => BlobError::Corrupted,
            BlobCryptoError::Randomness => BlobError::Randomness,
            BlobCryptoError::Encrypt => BlobError::Encryption,
        }
    }
}

/// A blob that was just written; becomes part of an [`Attachment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub id: BlobId,
    /// The only key that opens it.
    pub key: BlobKey,
    pub size: u64,
    pub content_hash: [u8; 32],
}

/// What [`BlobStore::collect_garbage`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GarbageReport {
    /// Unreferenced blobs and leftover temp files removed.
    pub removed: usize,
    /// Unreferenced blobs and temp files kept because they are recent.
    pub kept_recent: usize,
    /// Referenced blobs whose file doesn't exist.
    pub missing: Vec<BlobId>,
}

/// The directory of encrypted attachment blobs.
#[derive(Debug, Clone)]
pub struct BlobStore {
    dir: PathBuf,
}

impl BlobStore {
    /// The store in `dir` (created on the first write, owner-only).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The store next to the database file at `database_path`.
    pub fn beside_database(database_path: &Path) -> Self {
        Self::new(database_path.with_file_name("attachments"))
    }

    fn path_of(&self, id: BlobId) -> PathBuf {
        self.dir.join(format!("{}.{BLOB_EXTENSION}", id.to_hex()))
    }

    /// Encrypts `plaintext` under a fresh random key and id and writes it.
    /// Does I/O and encryption: call it off the UI thread.
    pub fn write(&self, plaintext: &[u8]) -> Result<StoredBlob, BlobError> {
        if plaintext.len() > MAX_ATTACHMENT_LEN {
            return Err(BlobError::TooLarge);
        }
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| BlobError::Randomness)?;
        let key = BlobKey::random()?;
        let sealed = crypto::seal_blob(&key, &id, plaintext)?;
        let id = BlobId(id);
        fs_atomic::write_new_atomically(&self.path_of(id), &sealed).map_err(BlobError::Io)?;
        Ok(StoredBlob { id, key, size: plaintext.len() as u64, content_hash: content_hash(plaintext) })
    }

    /// Reads and decrypts `attachment`'s blob with its key, checking that
    /// it is exactly the content the attachment describes.
    pub fn read(&self, attachment: &Attachment) -> Result<Zeroizing<Vec<u8>>, BlobError> {
        let limit = (MAX_ATTACHMENT_LEN + BLOB_OVERHEAD) as u64;
        let file = match File::open(self.path_of(attachment.blob_id)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(BlobError::Missing),
            Err(e) => return Err(BlobError::Io(e)),
        };
        let mut sealed = Vec::new();
        file.take(limit + 1).read_to_end(&mut sealed).map_err(BlobError::Io)?;
        if sealed.len() as u64 > limit {
            return Err(BlobError::Corrupted);
        }
        let plaintext = crypto::open_blob(&attachment.blob_key, &attachment.blob_id.0, &sealed)?;
        if plaintext.len() as u64 != attachment.size || content_hash(&plaintext) != attachment.content_hash {
            return Err(BlobError::Corrupted);
        }
        Ok(plaintext)
    }

    /// Marks a blob the database no longer refers to as retired now: its
    /// modification time becomes `now` (see the module documentation). One
    /// that doesn't exist is no error.
    pub(crate) fn retire(&self, id: BlobId, now: SystemTime) -> io::Result<()> {
        match fs_atomic::set_modified_durably(&self.path_of(id), now) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    /// Retires (see [`Self::retire`]) every blob in the directory that is
    /// not in `keep`, at `at`: for a restore, whose replaced version may
    /// refer to any of them. Regular files named like blobs only, never
    /// through a symlink. Returns how many were dated.
    pub(crate) fn retire_all_but(&self, keep: &HashSet<BlobId>, at: SystemTime) -> io::Result<usize> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut dated = 0;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let blob = name.to_str().and_then(|name| name.strip_suffix(&format!(".{BLOB_EXTENSION}")));
            if blob.and_then(BlobId::from_hex).is_none_or(|id| keep.contains(&id)) || !entry.file_type()?.is_file() {
                continue;
            }
            fs_atomic::set_modified_durably(&entry.path(), at)?;
            dated += 1;
        }
        Ok(dated)
    }

    /// Whether the blob `id` is there.
    pub(crate) fn contains(&self, id: BlobId) -> bool {
        self.path_of(id).is_file()
    }

    /// Deletes a blob; one that doesn't exist counts as deleted.
    pub fn remove(&self, id: BlobId) -> Result<(), BlobError> {
        match fs::remove_file(self.path_of(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(BlobError::Io(e)),
            _ => Ok(()),
        }
    }

    /// Deletes blobs not in `referenced` and leftover temp files of
    /// interrupted writes, and reports referenced blobs that are missing.
    /// Only ever touches regular files named like blobs (or their temp
    /// files), never through a symlink, and only those last modified long
    /// enough before `now` ([`UNREFERENCED_BLOB_GRACE`], a day for temp
    /// files): a blob written after `referenced` was taken, or a database
    /// older than its blobs, must not cost the user a document. A blob is
    /// deleted only if it was also last modified before `oldest_backup`,
    /// the content time of the database's oldest backup (see
    /// `crate::oldest_backup_time`): a blob retired later may belong to it.
    ///
    /// The first collection in a directory that blobs were dropped from by
    /// a Kontofux before 0.0.6 retires those blobs instead of deleting them
    /// (see the module documentation). A blob directory that is a symlink
    /// is refused: its documents are never deleted automatically (they may
    /// belong to another database).
    pub fn collect_garbage(
        &self,
        referenced: &HashSet<BlobId>,
        now: SystemTime,
        oldest_backup: Option<SystemTime>,
    ) -> Result<GarbageReport, BlobError> {
        let mut report = GarbageReport::default();
        match fs::symlink_metadata(&self.dir) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(BlobError::Io(io::Error::other(
                    "the attachments folder is a symbolic link: nothing in it is deleted automatically",
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                report.missing = sorted(referenced.iter().copied());
                return Ok(report);
            }
            Err(e) => return Err(BlobError::Io(e)),
        }
        let marker = self.dir.join(DATED_MARKER);
        let undated = fs::symlink_metadata(&marker).is_err();
        // Without backups no blob is needed by one, dated or not.
        let date_first = undated && oldest_backup.is_some();
        let entries = fs::read_dir(&self.dir).map_err(BlobError::Io)?;
        let mut present = HashSet::new();
        for entry in entries {
            let entry = entry.map_err(BlobError::Io)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let is_temp = name.starts_with('.') && name.contains(&format!(".{BLOB_EXTENSION}.tmp-"));
            let blob = name.strip_suffix(&format!(".{BLOB_EXTENSION}")).and_then(BlobId::from_hex);
            let garbage = match blob {
                Some(id) if referenced.contains(&id) => {
                    present.insert(id);
                    false
                }
                Some(_) => true,
                None => is_temp,
            };
            if !garbage {
                continue;
            }
            // The entry itself, not a symlink's target.
            let metadata = entry.metadata().map_err(BlobError::Io)?;
            if !metadata.file_type().is_file() {
                continue;
            }
            if !may_delete(is_temp, metadata.modified().ok(), now, oldest_backup) {
                report.kept_recent += 1;
                continue;
            }
            if date_first && !is_temp {
                // Dropped by an older Kontofux, maybe after a backup that
                // still refers to it was made: dated now, it stays as long
                // as the backups from before.
                fs_atomic::set_modified_durably(&entry.path(), now).map_err(BlobError::Io)?;
                report.kept_recent += 1;
                continue;
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => report.removed += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(BlobError::Io(e)),
            }
        }
        if undated {
            match fs_atomic::write_new_atomically(&marker, b"") {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(BlobError::Io(e)),
                _ => {}
            }
        }
        report.missing = sorted(referenced.difference(&present).copied());
        Ok(report)
    }
}

/// Whether an unreferenced blob (or, `is_temp`, a temp file of a blob
/// write) last modified at `modified` (`None`: unknown) may be deleted at
/// `now`: only once past its grace period, and a blob only if it was
/// retired before the content of the oldest backup (`oldest_backup`), which
/// may still refer to it otherwise. Temp files belong to no backup. An
/// unknown modification time, or one in the future (clock changes), counts
/// as recent.
fn may_delete(is_temp: bool, modified: Option<SystemTime>, now: SystemTime, oldest_backup: Option<SystemTime>) -> bool {
    let grace = if is_temp { TEMP_FILE_GRACE } else { UNREFERENCED_BLOB_GRACE };
    let past_grace = modified.and_then(|modified| now.duration_since(modified).ok()).is_some_and(|age| age >= grace);
    let before_backups =
        is_temp || oldest_backup.is_none_or(|backup| modified.is_some_and(|modified| modified < backup));
    past_grace && before_backups
}

fn sorted(ids: impl Iterator<Item = BlobId>) -> Vec<BlobId> {
    let mut ids: Vec<BlobId> = ids.collect();
    ids.sort_by_key(|id| id.0);
    ids
}

/// The statements of one account (see [`Database::statement_counts`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementCounts {
    pub total: usize,
    /// Statements the user hasn't opened yet.
    pub unviewed: usize,
}

/// An electronic statement to store with [`Database::add_statement`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStatement {
    pub account_id: u64,
    /// Display file name (untrusted text is fine: never used as a path).
    pub file_name: String,
    pub media_type: String,
    pub info: StatementInfo,
}

/// Why a statement was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentError {
    UnknownAccount(u64),
    /// The account already has this statement (attachment id).
    Duplicate(u64),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AttachmentError::UnknownAccount(id) => write!(f, "account {id} doesn't exist"),
            AttachmentError::Duplicate(id) => write!(f, "the statement is already stored (attachment {id})"),
        }
    }
}

impl std::error::Error for AttachmentError {}

impl Database {
    /// The attachment with `id`.
    pub fn attachment(&self, id: u64) -> Option<&Attachment> {
        self.attachments.iter().find(|attachment| attachment.id == id)
    }

    /// The stored statement of `account_id` with the content
    /// `content_hash`. Only the content makes a statement known: banks may
    /// number two documents alike (a corrected statement, another kind of
    /// document).
    pub fn find_statement(&self, account_id: u64, content_hash: &[u8; 32]) -> Option<&Attachment> {
        self.statements_iter(account_id).find(|attachment| &attachment.content_hash == content_hash)
    }

    /// Adds a statement whose content is the already written `blob`.
    /// Refuses (changing nothing) for an unknown account or a duplicate
    /// (see [`Self::find_statement`]); the caller then deletes the blob
    /// (keep its id: `blob` is consumed).
    pub fn add_statement(
        &mut self,
        statement: NewStatement,
        blob: StoredBlob,
        created_at: Timestamp,
    ) -> Result<u64, AttachmentError> {
        let NewStatement { account_id, file_name, media_type, info } = statement;
        let StoredBlob { id: blob_id, key: blob_key, size, content_hash } = blob;
        if self.account(account_id).is_none() {
            return Err(AttachmentError::UnknownAccount(account_id));
        }
        if let Some(existing) = self.find_statement(account_id, &content_hash) {
            return Err(AttachmentError::Duplicate(existing.id));
        }
        let id = crate::database::allocate_id(&mut self.next_ids.attachment, self.attachments.iter().map(|a| a.id));
        self.attachments.push(Attachment {
            id,
            kind: AttachmentKind::BankStatement,
            account_id: Some(account_id),
            transaction_id: None,
            file_name,
            media_type,
            size,
            content_hash,
            blob_id,
            blob_key,
            statement: Some(info),
            created_at,
        });
        Ok(id)
    }

    fn statements_iter(&self, account_id: u64) -> impl Iterator<Item = &Attachment> {
        self.attachments
            .iter()
            .filter(move |a| a.kind == AttachmentKind::BankStatement && a.account_id == Some(account_id))
    }

    /// The statements of `account_id`, newest first (by year and number,
    /// else period, else when they were received).
    pub fn statements_of(&self, account_id: u64) -> Vec<&Attachment> {
        let mut statements: Vec<&Attachment> = self.statements_iter(account_id).collect();
        let key = |a: &Attachment| {
            let info = a.statement.as_ref();
            (
                info.and_then(|i| i.year.zip(i.number)),
                info.and_then(|i| i.period_end.or(i.period_start)),
                a.created_at,
                a.id,
            )
        };
        statements.sort_by_key(|a| std::cmp::Reverse(key(a)));
        statements
    }

    /// How many statements each account has, and how many of them are
    /// unopened, in one pass. Accounts without statements are absent.
    pub fn statement_counts(&self) -> HashMap<u64, StatementCounts> {
        let mut counts: HashMap<u64, StatementCounts> = HashMap::new();
        for attachment in self.attachments.iter().filter(|a| a.kind == AttachmentKind::BankStatement) {
            let Some(account_id) = attachment.account_id else {
                continue;
            };
            let entry = counts.entry(account_id).or_default();
            entry.total += 1;
            if attachment.statement.as_ref().is_some_and(|info| !info.viewed) {
                entry.unviewed += 1;
            }
        }
        counts
    }

    /// Marks a statement as opened. Returns whether it changed.
    pub fn mark_statement_viewed(&mut self, id: u64) -> bool {
        let info = self.attachments.iter_mut().find(|a| a.id == id).and_then(|a| a.statement.as_mut());
        match info {
            Some(info) if !info.viewed => {
                info.viewed = true;
                true
            }
            _ => false,
        }
    }

    /// Removes an attachment's metadata; its blob becomes garbage (see
    /// [`BlobStore::collect_garbage`]).
    pub fn remove_attachment(&mut self, id: u64) -> Option<Attachment> {
        let index = self.attachments.iter().position(|a| a.id == id)?;
        Some(self.attachments.remove(index))
    }

    /// Every blob the database refers to.
    pub fn referenced_blobs(&self) -> HashSet<BlobId> {
        self.attachments.iter().map(|attachment| attachment.blob_id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;
    use crate::{AccountType, Currency, Money};

    const DAY: Duration = Duration::from_secs(86_400);

    fn age(path: &Path, by: Duration) {
        let modified = SystemTime::now() - by;
        File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }

    fn statement(account_id: u64, year: Option<i32>, number: Option<u32>) -> NewStatement {
        NewStatement {
            account_id,
            file_name: "statement.pdf".into(),
            media_type: "application/pdf".into(),
            info: StatementInfo { year, number, ..StatementInfo::default() },
        }
    }

    fn database() -> (Database, u64) {
        let mut db = Database::default();
        let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        (db, id)
    }

    #[test]
    fn blobs_round_trip_encrypted() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let document = b"%PDF-1.7 statement of account 4711".to_vec();

        let blob = store.write(&document).unwrap();

        let on_disk = fs::read(store.path_of(blob.id)).unwrap();
        assert!(!on_disk.windows(9).any(|w| w == b"statement"), "the file holds no plaintext");
        assert_eq!(on_disk.len(), document.len() + BLOB_OVERHEAD);
        let attachment = attachment_for(blob);
        assert_eq!(store.read(&attachment).unwrap().as_slice(), document.as_slice());
    }

    #[test]
    fn every_blob_gets_its_own_key() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let first = store.write(b"same").unwrap();
        let second = store.write(b"same").unwrap();
        assert_ne!(first.key, second.key);
        assert_eq!(attachment_for(first.clone()).blob_key, first.key, "kept in the attachment");
    }

    fn attachment_for(blob: StoredBlob) -> Attachment {
        let (mut db, account) = database();
        let id = db.add_statement(statement(account, None, None), blob, Timestamp(1)).unwrap();
        db.attachment(id).unwrap().clone()
    }

    #[test]
    fn tampered_swapped_or_foreign_blobs_are_refused() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let first = store.write(b"first document").unwrap();
        let second = store.write(b"second document").unwrap();

        // Another key.
        let foreign = Attachment { blob_key: second.key.clone(), ..attachment_for(first.clone()) };
        assert!(matches!(store.read(&foreign), Err(BlobError::Corrupted)));

        // One blob's file renamed to the other's id, opened with its key.
        fs::copy(store.path_of(first.id), store.path_of(second.id)).unwrap();
        let swapped = Attachment { blob_id: second.id, ..attachment_for(first.clone()) };
        assert!(matches!(store.read(&swapped), Err(BlobError::Corrupted)));

        // A flipped bit.
        let path = store.path_of(first.id);
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(matches!(store.read(&attachment_for(first)), Err(BlobError::Corrupted)));
    }

    #[test]
    fn content_must_match_the_metadata() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let blob = store.write(b"document").unwrap();
        let wrong_hash = Attachment { content_hash: [0; 32], ..attachment_for(blob.clone()) };
        assert!(matches!(store.read(&wrong_hash), Err(BlobError::Corrupted)));
        let wrong_size = Attachment { size: 3, ..attachment_for(blob.clone()) };
        assert!(matches!(store.read(&wrong_size), Err(BlobError::Corrupted)));
        store.remove(blob.id).unwrap();
        store.remove(blob.id).unwrap();
        assert!(matches!(store.read(&attachment_for(blob)), Err(BlobError::Missing)));
    }

    #[test]
    fn oversized_documents_are_refused() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        assert!(matches!(store.write(&vec![0; MAX_ATTACHMENT_LEN + 1]), Err(BlobError::TooLarge)));
    }

    #[test]
    fn garbage_collection_removes_only_old_unreferenced_blobs_and_temp_files() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let kept = store.write(b"kept").unwrap();
        age(&store.path_of(kept.id), 30 * DAY);
        let orphan = store.write(b"orphan").unwrap();
        age(&store.path_of(orphan.id), 8 * DAY);
        let missing = BlobId([7; 16]);
        let temp = dir.path().join(format!(".{}.kfxblob.tmp-1-ab", BlobId([9; 16]).to_hex()));
        fs::write(&temp, b"half").unwrap();
        age(&temp, 2 * DAY);
        fs::write(dir.path().join("notes.txt"), b"not ours").unwrap();
        age(&dir.path().join("notes.txt"), 30 * DAY);
        fs::create_dir(dir.path().join(format!("{}.kfxblob", BlobId([8; 16]).to_hex()))).unwrap();

        let report = store.collect_garbage(&HashSet::from([kept.id, missing]), SystemTime::now(), None).unwrap();

        assert_eq!(report, GarbageReport { removed: 2, kept_recent: 0, missing: vec![missing] });
        assert!(store.path_of(kept.id).exists());
        assert!(!store.path_of(orphan.id).exists());
        assert!(!temp.exists());
        assert!(dir.path().join("notes.txt").exists(), "unknown files are never touched");
        assert!(dir.path().join(DATED_MARKER).exists(), "without backups nothing needed dating");
    }

    #[test]
    fn garbage_collection_spares_blobs_written_after_the_snapshot() {
        // A statement stored while the collection runs (or a database file
        // older than its blobs): not in `referenced`, but recent.
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let referenced = HashSet::new();
        let fresh = store.write(b"just stored").unwrap();
        let temp = dir.path().join(format!(".{}.kfxblob.tmp-1-ab", BlobId([9; 16]).to_hex()));
        fs::write(&temp, b"in flight").unwrap();
        let week_old = store.write(b"six days").unwrap();
        age(&store.path_of(week_old.id), 6 * DAY);

        let report = store.collect_garbage(&referenced, SystemTime::now(), None).unwrap();

        assert_eq!(report, GarbageReport { removed: 0, kept_recent: 3, missing: vec![] });
        assert!(store.path_of(fresh.id).exists());
        assert!(store.path_of(week_old.id).exists());
        assert!(temp.exists());
    }

    /// A blob retired after the oldest backup was made may belong to that
    /// backup: it stays until the backup is gone, however old it is.
    #[test]
    fn garbage_collection_keeps_blobs_a_backup_may_still_need() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        mark_dated(&dir);
        let now = SystemTime::now();
        let retired_before = store.write(b"retired before the oldest backup").unwrap();
        store.retire(retired_before.id, now - 40 * DAY).unwrap();
        let retired_after = store.write(b"retired after it").unwrap();
        store.retire(retired_after.id, now - 20 * DAY).unwrap();
        let temp = dir.path().join(format!(".{}.kfxblob.tmp-1-ab", BlobId([9; 16]).to_hex()));
        fs::write(&temp, b"half").unwrap();
        age(&temp, 2 * DAY);
        let oldest_backup = now - 30 * DAY;

        let report = store.collect_garbage(&HashSet::new(), now, Some(oldest_backup)).unwrap();

        assert_eq!(report, GarbageReport { removed: 2, kept_recent: 1, missing: vec![] });
        assert!(!store.path_of(retired_before.id).exists());
        assert!(store.path_of(retired_after.id).exists());
        assert!(!temp.exists(), "temp files belong to no backup");
    }

    /// What a Kontofux from 0.0.6 on leaves: every unreferenced blob is
    /// dated by when it was dropped.
    fn mark_dated(dir: &TempDir) {
        fs::write(dir.path().join(DATED_MARKER), b"").unwrap();
    }

    /// Kontofux before 0.0.6 left a dropped blob with the time it was
    /// written, maybe long before a backup that still refers to it: the
    /// first collection dates it instead of deleting it, so it stays as
    /// long as the backups from before.
    #[test]
    fn the_first_collection_after_the_upgrade_dates_old_drops_instead_of_deleting_them() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let now = SystemTime::now();
        let dropped_by_0_0_5 = store.write(b"removed in the last session").unwrap();
        age(&store.path_of(dropped_by_0_0_5.id), 60 * DAY);
        let temp = dir.path().join(format!(".{}.kfxblob.tmp-1-ab", BlobId([9; 16]).to_hex()));
        fs::write(&temp, b"half").unwrap();
        age(&temp, 2 * DAY);
        let backup = now - 10 * DAY;

        let report = store.collect_garbage(&HashSet::new(), now, Some(backup)).unwrap();

        assert_eq!(report, GarbageReport { removed: 1, kept_recent: 1, missing: vec![] });
        assert!(!temp.exists(), "temp files belong to no backup");
        let blob_file = store.path_of(dropped_by_0_0_5.id);
        assert_eq!(fs::metadata(&blob_file).unwrap().modified().unwrap(), now, "dated");
        assert!(dir.path().join(DATED_MARKER).exists());

        let later = now + 30 * DAY;
        assert_eq!(store.collect_garbage(&HashSet::new(), later, Some(backup)).unwrap().removed, 0);
        assert!(blob_file.exists(), "kept while the backup from before is there");
        assert_eq!(store.collect_garbage(&HashSet::new(), later, Some(now + DAY)).unwrap().removed, 1);
        assert!(!blob_file.exists(), "collected once the backups from before are gone");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_blob_directory_is_never_collected() {
        let dir = TempDir::new("blobs-link");
        let elsewhere = TempDir::new("blobs-elsewhere");
        let blob = BlobStore::new(elsewhere.path()).write(b"another database's").unwrap();
        age(&BlobStore::new(elsewhere.path()).path_of(blob.id), 60 * DAY);
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("attachments")).unwrap();
        let store = BlobStore::new(dir.path().join("attachments"));

        let collected = store.collect_garbage(&HashSet::new(), SystemTime::now(), None);

        assert!(matches!(collected, Err(BlobError::Io(_))), "{collected:?}");
        assert!(store.path_of(blob.id).exists());
        assert!(!elsewhere.path().join(DATED_MARKER).exists(), "nothing written through it");
    }

    #[test]
    fn what_may_be_deleted_depends_on_age_and_the_oldest_backup() {
        let now = SystemTime::UNIX_EPOCH + 1_000 * DAY;
        let (old, older) = (Some(now - 20 * DAY), Some(now - 40 * DAY));
        let backup = Some(now - 30 * DAY);
        let cases = [
            // (is_temp, modified, oldest_backup, may delete)
            (false, older, None, true),
            (false, Some(now - 6 * DAY), None, false),
            (false, Some(now + DAY), None, false),
            (false, None, None, false),
            (false, older, backup, true),
            (false, old, backup, false),
            (false, backup, backup, false),
            (false, None, backup, false),
            (true, Some(now - 2 * DAY), backup, true),
            (true, Some(now - DAY / 2), None, false),
            (true, None, backup, false),
        ];
        for (is_temp, modified, oldest_backup, expected) in cases {
            assert_eq!(
                may_delete(is_temp, modified, now, oldest_backup),
                expected,
                "{is_temp} {modified:?} {oldest_backup:?}"
            );
        }
    }

    #[test]
    fn retiring_a_blob_dates_it_and_a_missing_one_is_no_error() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let blob = store.write(b"document").unwrap();
        let at = SystemTime::UNIX_EPOCH + 1_000 * DAY;

        store.retire(blob.id, at).unwrap();

        assert_eq!(fs::metadata(store.path_of(blob.id)).unwrap().modified().unwrap(), at);
        assert_eq!(fs::read(store.path_of(blob.id)).unwrap().len(), b"document".len() + BLOB_OVERHEAD, "unchanged");
        store.retire(BlobId([3; 16]), at).unwrap();
        assert!(!store.path_of(BlobId([3; 16])).exists(), "not created");
    }

    #[cfg(unix)]
    #[test]
    fn garbage_collection_never_follows_symlinks() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path());
        let target = dir.path().join("target");
        fs::write(&target, b"not ours").unwrap();
        age(&target, 30 * DAY);
        std::os::unix::fs::symlink(&target, store.path_of(BlobId([5; 16]))).unwrap();

        let report = store.collect_garbage(&HashSet::new(), SystemTime::now() + 30 * DAY, None).unwrap();

        assert_eq!(report.removed, 0);
        assert!(target.exists());
        assert!(fs::symlink_metadata(store.path_of(BlobId([5; 16]))).is_ok());
    }

    #[test]
    fn garbage_collection_without_a_directory_reports_missing_blobs() {
        let dir = TempDir::new("blobs");
        let store = BlobStore::new(dir.path().join("absent"));
        let report = store.collect_garbage(&HashSet::from([BlobId([1; 16])]), SystemTime::now(), None).unwrap();
        assert_eq!(report.missing, [BlobId([1; 16])]);
    }

    #[test]
    fn blob_ids_round_trip_as_hex() {
        let id = BlobId([0x0f, 0xa0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 0xff]);
        assert_eq!(BlobId::from_hex(&id.to_hex()), Some(id));
        for bad in ["", "0F", &"g".repeat(32), &"0".repeat(31), &id.to_hex().to_uppercase()] {
            assert_eq!(BlobId::from_hex(bad), None, "{bad}");
        }
    }

    fn blob(hash: u8) -> StoredBlob {
        StoredBlob { id: BlobId([hash; 16]), key: BlobKey::from_bytes(&[hash; 32]), size: 1, content_hash: [hash; 32] }
    }

    /// Regression: a document with a stored statement's year and number
    /// counted as stored whatever its content (a corrected statement, or
    /// two documents the bank numbers alike), so it was acknowledged to the
    /// bank and lost.
    #[test]
    fn statements_are_deduplicated_by_content_only() {
        let (mut db, account) = database();
        let first = db.add_statement(statement(account, Some(2026), Some(5)), blob(1), Timestamp(1)).unwrap();

        assert_eq!(
            db.add_statement(statement(account, None, None), blob(1), Timestamp(2)),
            Err(AttachmentError::Duplicate(first))
        );
        assert!(
            db.add_statement(statement(account, Some(2026), Some(5)), blob(2), Timestamp(2)).is_ok(),
            "the same number with other content is another document"
        );
        assert!(db.add_statement(statement(account, None, None), blob(4), Timestamp(3)).is_ok(), "unnumbered");
        assert_eq!(
            db.add_statement(statement(99, None, None), blob(5), Timestamp(2)),
            Err(AttachmentError::UnknownAccount(99))
        );
        assert_eq!(db.statements_of(account).len(), 3);
    }

    #[test]
    fn statements_list_newest_first_and_track_viewing() {
        let (mut db, account) = database();
        let old = db.add_statement(statement(account, Some(2026), Some(4)), blob(1), Timestamp(5)).unwrap();
        let new = db.add_statement(statement(account, Some(2026), Some(5)), blob(2), Timestamp(1)).unwrap();
        let ids: Vec<u64> = db.statements_of(account).iter().map(|a| a.id).collect();
        assert_eq!(ids, [new, old]);
        assert_eq!(db.statement_counts()[&account], StatementCounts { total: 2, unviewed: 2 });

        assert!(db.mark_statement_viewed(new));
        assert!(!db.mark_statement_viewed(new));
        assert_eq!(db.statement_counts(), HashMap::from([(account, StatementCounts { total: 2, unviewed: 1 })]));

        assert!(db.remove_attachment(old).is_some());
        assert_eq!(db.referenced_blobs(), HashSet::from([BlobId([2; 16])]));
    }

    #[test]
    fn attachment_ids_are_not_reused_after_removing_the_newest() {
        let (mut db, account) = database();
        let first = db.add_statement(statement(account, None, None), blob(1), Timestamp(1)).unwrap();
        let newest = db.add_statement(statement(account, None, None), blob(2), Timestamp(1)).unwrap();
        db.remove_attachment(newest);

        let next = db.add_statement(statement(account, None, None), blob(3), Timestamp(1)).unwrap();

        assert!(next > newest && newest > first);
    }

    #[test]
    fn removing_an_account_removes_its_statements() {
        let (mut db, account) = database();
        db.add_statement(statement(account, None, None), blob(1), Timestamp(1)).unwrap();
        db.remove_account(account);
        assert!(db.attachments.is_empty());
    }
}
