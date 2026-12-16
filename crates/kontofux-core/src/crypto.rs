/* crypto.rs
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

// Encryption envelope of the database file, and of attachment blobs.
//
// Envelope version 1 (current; all integers little-endian):
//
//   offset len
//   0      4   magic "KFX1"
//   4      1   envelope version = 1
//   ---- key block (changes only with the password or the KDF cost) ----
//   5      1   KDF algorithm: 1 = Argon2id, version 0x13
//   6      4   Argon2 m_cost (KiB)
//   10     4   Argon2 t_cost (iterations)
//   14     4   Argon2 p_cost (lanes)
//   18     16  Argon2 salt
//   34     24  key-wrap nonce
//   58     48  wrapped data key: XChaCha20-Poly1305(KEK, data key),
//              AAD = bytes 0..34
//   106    16  header check: the first 16 bytes of BLAKE2s-256(bytes 0..106)
//   ---- payload ----
//   122    4   schema version of the plaintext
//   126    24  payload nonce (fresh for every save)
//   150    ..  XChaCha20-Poly1305(data key, plaintext), AAD = bytes 0..150
//
// The data key is 32 random bytes. The key-encryption key (KEK) is derived
// from the password with Argon2id using the parameters stored in the
// header. Consequences:
//   - Argon2 runs once per unlock, never per save: saving only re-encrypts
//     the payload with the cached data key and a fresh random nonce
//     (XChaCha20's 192-bit nonces make random nonces safe for any realistic
//     number of saves).
//   - The whole header is authenticated, so neither the schema version nor
//     the KDF parameters can be altered without detection.
//   - The header check is unkeyed: it is no defence against deliberate
//     changes (the AEAD tags are), but it tells accidental damage of the
//     key block apart from a wrong password, and keeps damaged KDF
//     parameters from being used at all.
//   - A wrong password is detected reliably by the key unwrap; a payload
//     that fails authentication after a successful unwrap is genuinely
//     damaged.
//   - The data key encrypts only the database. A password change generates
//     a new one (`DatabaseKey::rekey`), so the old password together with
//     an old copy of the file opens nothing written after the change.
//     Attachment blobs each have their own random key (`BlobKey`), kept in
//     their `Attachment` record inside the database, so they need no
//     re-encryption when the data key changes.

use std::fmt;
use std::mem::MaybeUninit;

use argon2::{Algorithm, Argon2, Block, Params, Version};
use blake2::{Blake2s256, Digest};
use chacha20poly1305::aead::{Aead, AeadInOut, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::{Corruption, DatabaseError, FormatVersion};

const MAGIC: &[u8; 4] = b"KFX1";
const ENVELOPE_CURRENT: u8 = 1;
const KDF_ARGON2ID_V13: u8 = 1;

const SALT_LEN: usize = 16;
pub(crate) const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 16;
const CHECK_LEN: usize = 16;

const PREFIX_LEN: usize = MAGIC.len() + 1;
const KDF_PARAMS_AT: usize = PREFIX_LEN + 1;
const SALT_AT: usize = KDF_PARAMS_AT + 3 * 4;
const WRAP_AAD_END: usize = SALT_AT + SALT_LEN; // 34
const WRAPPED_END: usize = WRAP_AAD_END + NONCE_LEN + KEY_LEN + TAG_LEN; // 106
const KEY_BLOCK_END: usize = WRAPPED_END + CHECK_LEN; // 122
pub(crate) const KEY_BLOCK_LEN: usize = KEY_BLOCK_END - PREFIX_LEN;
const PAYLOAD_NONCE_AT: usize = KEY_BLOCK_END + 4;
const HEADER_LEN: usize = PAYLOAD_NONCE_AT + NONCE_LEN; // 150

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KdfParams {
    pub(crate) m_cost_kib: u32,
    pub(crate) t_cost: u32,
    pub(crate) p_cost: u32,
}

impl KdfParams {
    /// Used for new databases, and the minimum a password change or an
    /// unlock raises an existing database to. An attacker holding the file
    /// can brute-force the password offline without limit, so the KDF is
    /// deliberately expensive (roughly half a second on typical desktop
    /// hardware).
    ///
    /// Raising it gives every database a new key block at its next unlock,
    /// with the same password: its backups would then count as having
    /// another password (`backups::PasswordEra`), ask for "the password
    /// this backup was made with" and be offered for the bulk delete. Teach
    /// the backups which key blocks share the password first.
    pub(crate) const RECOMMENDED: KdfParams = KdfParams { m_cost_kib: 64 * 1024, t_cost: 3, p_cost: 4 };

    /// Upper bounds for parameters read from a file. The parameters are
    /// used before the password can be checked, so without bounds a crafted
    /// file could make the app allocate many GiB or spin for hours.
    const MAX_M_COST_KIB: u32 = 1024 * 1024; // 1 GiB
    const MAX_T_COST: u32 = 10;
    const MAX_P_COST: u32 = 16;

    /// `None` outside the bounds above or below Argon2's own minimums.
    fn to_argon2(self) -> Option<Params> {
        let in_bounds = self.m_cost_kib <= Self::MAX_M_COST_KIB
            && self.t_cost <= Self::MAX_T_COST
            && self.p_cost <= Self::MAX_P_COST;
        if !in_bounds {
            return None;
        }
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(KEY_LEN)).ok()
    }

    /// Each component raised to at least `minimum`'s. Argon2 needs
    /// `m >= 8 * p`; both inputs satisfy it, so the result does too.
    fn at_least(self, minimum: KdfParams) -> KdfParams {
        KdfParams {
            m_cost_kib: self.m_cost_kib.max(minimum.m_cost_kib),
            t_cost: self.t_cost.max(minimum.t_cost),
            p_cost: self.p_cost.max(minimum.p_cost),
        }
    }

    fn read(bytes: &[u8]) -> KdfParams {
        let u32_at = |offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"));
        KdfParams { m_cost_kib: u32_at(0), t_cost: u32_at(4), p_cost: u32_at(8) }
    }

    fn write(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.m_cost_kib.to_le_bytes());
        out.extend_from_slice(&self.t_cost.to_le_bytes());
        out.extend_from_slice(&self.p_cost.to_le_bytes());
    }
}

/// 32 key bytes on the heap, wiped on drop. Boxed so that moving the owner
/// moves only a pointer: every by-value copy of an inline array would be a
/// copy of the key left behind unwiped.
struct SecretKey(Box<[u8; KEY_LEN]>);

impl SecretKey {
    fn zeroed() -> Self {
        SecretKey(Box::new([0; KEY_LEN]))
    }

    fn random() -> Result<Self, getrandom::Error> {
        let mut key = Self::zeroed();
        getrandom::fill(key.0.as_mut_slice())?;
        Ok(key)
    }

    fn copy_of(bytes: &[u8; KEY_LEN]) -> Self {
        let mut key = Self::zeroed();
        key.0.copy_from_slice(bytes);
        key
    }

    /// An AEAD instance with this key. The cipher keeps its own copy of the
    /// key, which it wipes on drop (`chacha20poly1305`'s `zeroize`
    /// feature, pinned by `the_aead_wipes_its_key_copy`).
    fn cipher(&self) -> XChaCha20Poly1305 {
        let key: &Key = (&*self.0).into();
        XChaCha20Poly1305::new(key)
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.as_mut_slice().zeroize();
    }
}

impl ZeroizeOnDrop for SecretKey {}

/// The unlocked key material of one database: the data key that encrypts
/// the payload, plus the header block holding the same key wrapped with the
/// password-derived key. Holding this allows saving without the password.
///
/// The data key lives in zeroize-on-drop heap memory and is never printed.
pub struct DatabaseKey {
    data_key: SecretKey,
    key_block: [u8; KEY_BLOCK_LEN],
}

impl fmt::Debug for DatabaseKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DatabaseKey { .. }")
    }
}

impl DatabaseKey {
    /// Generates a fresh random data key and wraps it with a key derived
    /// from `password` (runs Argon2id with `params`).
    pub(crate) fn create(password: &str, params: KdfParams) -> Result<Self, DatabaseError> {
        let data_key = SecretKey::random().map_err(|_| DatabaseError::Randomness)?;
        Self::wrap(data_key, password, params)
    }

    /// A new key for the same database under `new_password`, provided
    /// `current_password` is the password this key was unlocked or created
    /// with: a fresh random data key (so nothing encrypted with it can be
    /// opened with the old password and an old copy of the file), wrapped
    /// with KDF parameters of at least `minimum`. Runs Argon2id twice.
    pub(crate) fn rekey(
        &self,
        current_password: &str,
        new_password: &str,
        minimum: KdfParams,
    ) -> Result<Self, DatabaseError> {
        self.verify(current_password)?;
        Self::create(new_password, self.kdf_params().at_least(minimum))
    }

    /// The same key (data key and key block) in memory of its own, for a
    /// second owner (a backup opened with the session's key).
    pub(crate) fn duplicate(&self) -> Self {
        DatabaseKey { data_key: SecretKey::copy_of(&self.data_key.0), key_block: self.key_block }
    }

    /// The bytes this key writes into the header after the envelope version.
    pub(crate) fn key_block(&self) -> &[u8; KEY_BLOCK_LEN] {
        &self.key_block
    }

    fn kdf_params(&self) -> KdfParams {
        KdfParams::read(&self.key_block[KDF_PARAMS_AT - PREFIX_LEN..])
    }

    /// Succeeds if `password` unwraps this key's own key block.
    fn verify(&self, password: &str) -> Result<(), DatabaseError> {
        let mut header = [0u8; KEY_BLOCK_END];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        header[MAGIC.len()] = ENVELOPE_CURRENT;
        header[PREFIX_LEN..].copy_from_slice(&self.key_block);
        // The block was made from this key's data key, so a successful
        // unwrap is all the proof needed.
        Self::unlock(password, &header).map(drop)
    }

    /// This key's data key wrapped again for the same `password` with KDF
    /// parameters of at least `minimum`, or `None` if they already are.
    /// `password` must be the one this key was just unlocked with.
    fn with_kdf_at_least(&self, password: &str, minimum: KdfParams) -> Result<Option<Self>, DatabaseError> {
        let current = self.kdf_params();
        let target = current.at_least(minimum);
        if target == current {
            return Ok(None);
        }
        Self::wrap(SecretKey::copy_of(&self.data_key.0), password, target).map(Some)
    }

    /// Wraps `data_key` with a key derived from `password` under a fresh
    /// random salt.
    fn wrap(data_key: SecretKey, password: &str, params: KdfParams) -> Result<Self, DatabaseError> {
        // Our own parameters, not a file's: out of range is a bug here.
        let argon2_params = params.to_argon2().ok_or(DatabaseError::KeyDerivation)?;

        let salt: [u8; SALT_LEN] = random_array().map_err(|_| DatabaseError::Randomness)?;
        let wrap_nonce: [u8; NONCE_LEN] = random_array().map_err(|_| DatabaseError::Randomness)?;

        let mut header = Vec::with_capacity(KEY_BLOCK_END);
        header.extend_from_slice(MAGIC);
        header.push(ENVELOPE_CURRENT);
        header.push(KDF_ARGON2ID_V13);
        params.write(&mut header);
        header.extend_from_slice(&salt);
        debug_assert_eq!(header.len(), WRAP_AAD_END);

        let kek = derive_key(password, &salt, argon2_params)?;
        let wrapped = kek
            .cipher()
            .encrypt(nonce_ref(&wrap_nonce), Payload { msg: data_key.0.as_slice(), aad: &header })
            .map_err(|_| DatabaseError::Encryption)?;
        header.extend_from_slice(&wrap_nonce);
        header.extend_from_slice(&wrapped);
        debug_assert_eq!(header.len(), WRAPPED_END);
        let check = header_check(&header);
        header.extend_from_slice(&check);

        let mut key_block = [0u8; KEY_BLOCK_LEN];
        key_block.copy_from_slice(&header[PREFIX_LEN..]);
        Ok(DatabaseKey { data_key, key_block })
    }

    /// Re-derives the KEK from `password` and unwraps the data key stored
    /// in `header` (the first [`KEY_BLOCK_END`] bytes of the file).
    fn unlock(password: &str, header: &[u8]) -> Result<Self, DatabaseError> {
        if header_check(&header[..WRAPPED_END]) != header[WRAPPED_END..KEY_BLOCK_END] {
            return Err(DatabaseError::Corrupted(Corruption::Header));
        }
        if header[PREFIX_LEN] != KDF_ARGON2ID_V13 {
            return Err(DatabaseError::Corrupted(Corruption::KdfParameters));
        }
        let params = KdfParams::read(&header[KDF_PARAMS_AT..])
            .to_argon2()
            .ok_or(DatabaseError::Corrupted(Corruption::KdfParameters))?;
        let salt = &header[SALT_AT..WRAP_AAD_END];
        let wrap_nonce = &header[WRAP_AAD_END..WRAP_AAD_END + NONCE_LEN];
        let wrapped = &header[WRAP_AAD_END + NONCE_LEN..WRAPPED_END];

        let kek = derive_key(password, salt, params)?;
        let unwrapped = Zeroizing::new(
            kek.cipher()
                .decrypt(nonce_ref(wrap_nonce), Payload { msg: wrapped, aad: &header[..WRAP_AAD_END] })
                .map_err(|_| DatabaseError::WrongPassword)?,
        );
        let unwrapped: &[u8; KEY_LEN] =
            unwrapped.as_slice().try_into().map_err(|_| DatabaseError::Corrupted(Corruption::Header))?;

        let mut key_block = [0u8; KEY_BLOCK_LEN];
        key_block.copy_from_slice(&header[PREFIX_LEN..KEY_BLOCK_END]);
        Ok(DatabaseKey { data_key: SecretKey::copy_of(unwrapped), key_block })
    }
}

/// The result of opening a sealed file: the key, reusable for saving, and
/// the plaintext together with the schema version the header declares.
pub(crate) struct Opened {
    pub(crate) key: DatabaseKey,
    /// `key`'s KDF parameters were raised (the file still has the old key
    /// block until it is saved with `key`).
    pub(crate) kdf_upgraded: bool,
    pub(crate) schema_version: u32,
    pub(crate) plaintext: Zeroizing<Vec<u8>>,
}

/// Encrypts `plaintext` (encoded with schema `schema_version`) under `key`
/// with a fresh nonce, returning the complete file contents.
///
/// Allocates exactly one buffer of the file's size and encrypts in it, in
/// place: a database of S bytes costs S here, not a ciphertext and a copy
/// of it besides. The buffer holds plaintext until it is encrypted, so it
/// is wiped if encrypting fails.
pub(crate) fn seal(key: &DatabaseKey, schema_version: u32, plaintext: &[u8]) -> Result<Vec<u8>, DatabaseError> {
    let nonce: [u8; NONCE_LEN] = random_array().map_err(|_| DatabaseError::Randomness)?;

    let mut sealed = Zeroizing::new(Vec::with_capacity(HEADER_LEN + plaintext.len() + TAG_LEN));
    sealed.extend_from_slice(MAGIC);
    sealed.push(ENVELOPE_CURRENT);
    sealed.extend_from_slice(&key.key_block);
    sealed.extend_from_slice(&schema_version.to_le_bytes());
    sealed.extend_from_slice(&nonce);
    debug_assert_eq!(sealed.len(), HEADER_LEN);
    sealed.extend_from_slice(plaintext);

    let (header, payload) = sealed.split_at_mut(HEADER_LEN);
    let tag = key
        .data_key
        .cipher()
        .encrypt_inout_detached(nonce_ref(&nonce), header, payload.into())
        .map_err(|_| DatabaseError::Encryption)?;
    sealed.extend_from_slice(&tag);
    debug_assert_eq!(sealed.len(), sealed.capacity());
    // Encrypted now: nothing left to wipe.
    Ok(std::mem::take(&mut *sealed))
}

/// Decrypts a file produced by [`seal`].
///
/// Version checks happen before the (expensive) key derivation, so a file
/// from a newer Kontofux is reported as such immediately and regardless of
/// the password. Schema versions above `newest_schema` are refused.
///
/// If the file's KDF parameters are below `minimum_kdf`, the returned key
/// is wrapped again with stronger ones (one more Argon2 run, with the
/// password that was just verified); see [`Opened::kdf_upgraded`].
pub(crate) fn open(
    password: &str,
    sealed: &[u8],
    newest_schema: u32,
    minimum_kdf: KdfParams,
) -> Result<Opened, DatabaseError> {
    let schema_version = check_versions(sealed, newest_schema)?;
    let key = DatabaseKey::unlock(password, &sealed[..KEY_BLOCK_END])?;
    let plaintext = decrypt_payload(&key, sealed)?;

    // Opportunistic: if no stronger key can be made now, the old one still
    // works and the next unlock tries again.
    let (key, kdf_upgraded) = match key.with_kdf_at_least(password, minimum_kdf) {
        Ok(Some(upgraded)) => (upgraded, true),
        Ok(None) | Err(_) => (key, false),
    };
    Ok(Opened { key, kdf_upgraded, schema_version, plaintext })
}

/// Decrypts a file produced by [`seal`] with an already unlocked `key`,
/// without the password and its key derivation: for a copy of the
/// database (a backup) that still has `key`'s key block. A file with
/// another key block (made before a password change) is refused with
/// [`DatabaseError::WrongPassword`]: it opens only with its own password.
/// Returns the schema version and the plaintext.
pub(crate) fn open_with_key(
    key: &DatabaseKey,
    sealed: &[u8],
    newest_schema: u32,
) -> Result<(u32, Zeroizing<Vec<u8>>), DatabaseError> {
    let schema_version = check_versions(sealed, newest_schema)?;
    if file_key_block(sealed) != Some(key.key_block.as_slice()) {
        return Err(DatabaseError::WrongPassword);
    }
    Ok((schema_version, decrypt_payload(key, sealed)?))
}

/// Checks the magic bytes, the envelope and the schema version of a sealed
/// file before anything is derived or decrypted (a file from a newer
/// Kontofux is reported as such, whatever the password); returns the
/// schema version.
fn check_versions(sealed: &[u8], newest_schema: u32) -> Result<u32, DatabaseError> {
    if sealed.len() < PREFIX_LEN || &sealed[..MAGIC.len()] != MAGIC {
        return Err(DatabaseError::NotADatabase);
    }
    let envelope = sealed[MAGIC.len()];
    if envelope > ENVELOPE_CURRENT {
        return Err(DatabaseError::UnsupportedVersion(FormatVersion::Envelope(envelope)));
    }
    if envelope != ENVELOPE_CURRENT {
        // Version 0 was never written.
        return Err(DatabaseError::NotADatabase);
    }
    if sealed.len() < HEADER_LEN + TAG_LEN {
        return Err(DatabaseError::Corrupted(Corruption::Truncated));
    }
    let schema_version = u32::from_le_bytes(sealed[KEY_BLOCK_END..PAYLOAD_NONCE_AT].try_into().expect("4 bytes"));
    if schema_version > newest_schema {
        return Err(DatabaseError::UnsupportedVersion(FormatVersion::Schema(schema_version)));
    }
    Ok(schema_version)
}

/// Decrypts the payload of `sealed` (checked by [`check_versions`]) with
/// `key`'s data key.
fn decrypt_payload(key: &DatabaseKey, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, DatabaseError> {
    let (header, ciphertext) = sealed.split_at(HEADER_LEN);
    let plaintext = key
        .data_key
        .cipher()
        .decrypt(nonce_ref(&header[PAYLOAD_NONCE_AT..]), Payload { msg: ciphertext, aad: header })
        .map_err(|_| DatabaseError::Corrupted(Corruption::Payload))?;
    Ok(Zeroizing::new(plaintext))
}

/// The payload nonce of a sealed file, which changes with every save:
/// identifies one written version of the file. `None` if `sealed` is too
/// short to have one or isn't a database file.
pub(crate) fn payload_nonce(sealed: &[u8]) -> Option<[u8; NONCE_LEN]> {
    if sealed.len() < HEADER_LEN || &sealed[..MAGIC.len()] != MAGIC {
        return None;
    }
    sealed[PAYLOAD_NONCE_AT..HEADER_LEN].try_into().ok()
}

/// The schema version a sealed file's header names, unauthenticated: for
/// labels and logs only, never to decide how to read it. `None` if
/// `sealed` is too short to name one or isn't a database file.
pub(crate) fn schema_version(sealed: &[u8]) -> Option<u32> {
    if sealed.len() < PAYLOAD_NONCE_AT || &sealed[..MAGIC.len()] != MAGIC {
        return None;
    }
    Some(u32::from_le_bytes(sealed[KEY_BLOCK_END..PAYLOAD_NONCE_AT].try_into().ok()?))
}

/// Bytes [`payload_nonce`] and [`schema_version`] need to see.
pub(crate) const HEADER_BYTES: usize = HEADER_LEN;

/// The key block of a sealed file (what [`DatabaseKey::key_block`] is for
/// the key that wrote it); `None` if `sealed` is too short.
pub(crate) fn file_key_block(sealed: &[u8]) -> Option<&[u8]> {
    sealed.get(PREFIX_LEN..KEY_BLOCK_END)
}

fn header_check(header: &[u8]) -> [u8; CHECK_LEN] {
    let digest = Blake2s256::digest(header);
    let mut check = [0u8; CHECK_LEN];
    check.copy_from_slice(&digest[..CHECK_LEN]);
    check
}

/// The key of one attachment blob: 32 random bytes made by
/// [`crate::BlobStore::write`] and kept in the blob's
/// [`crate::Attachment`] record, i.e. inside the encrypted database. Wiped
/// on drop, never printed.
pub struct BlobKey(SecretKey);

impl BlobKey {
    pub(crate) fn random() -> Result<Self, BlobCryptoError> {
        SecretKey::random().map(BlobKey).map_err(|_| BlobCryptoError::Randomness)
    }

    /// A key with the given bytes. Real keys come from
    /// [`crate::BlobStore::write`]; this is for stand-ins in tests.
    pub fn from_bytes(bytes: &[u8; KEY_LEN]) -> Self {
        BlobKey(SecretKey::copy_of(bytes))
    }
}

impl Clone for BlobKey {
    fn clone(&self) -> Self {
        BlobKey(SecretKey::copy_of(&self.0 .0))
    }
}

impl PartialEq for BlobKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 .0 == other.0 .0
    }
}

impl Eq for BlobKey {}

impl fmt::Debug for BlobKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BlobKey(<redacted>)")
    }
}

impl Serialize for BlobKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0 .0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BlobKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut bytes = <[u8; KEY_LEN]>::deserialize(deserializer)?;
        let key = BlobKey::from_bytes(&bytes);
        bytes.zeroize();
        Ok(key)
    }
}

/// Magic of an attachment blob file. Differs from the database's, so the
/// two kinds of ciphertext can never be swapped: the AAD of each starts
/// with its own magic (and their keys differ as well).
const BLOB_MAGIC: &[u8; 4] = b"KFXB";
const BLOB_VERSION: u8 = 1;
const BLOB_HEADER_LEN: usize = BLOB_MAGIC.len() + 1 + NONCE_LEN;

/// Bytes a sealed blob adds to its plaintext.
pub(crate) const BLOB_OVERHEAD: usize = BLOB_HEADER_LEN + TAG_LEN;

/// Why a blob could not be sealed or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlobCryptoError {
    /// Not a blob of a version this build reads.
    Format,
    /// Authentication failed: damaged, opened with another blob's key, or
    /// stored under another id.
    Authentication,
    /// Encryption failed (not expected to happen).
    Encrypt,
    Randomness,
}

/// Encrypts an attachment blob with its own `key`:
/// `"KFXB" | version 1 | 24-byte nonce | XChaCha20-Poly1305(plaintext)`,
/// authenticated together with the header and the blob's id (so a blob
/// renamed to another id doesn't open).
pub(crate) fn seal_blob(key: &BlobKey, id: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>, BlobCryptoError> {
    let nonce: [u8; NONCE_LEN] = random_array().map_err(|_| BlobCryptoError::Randomness)?;
    let mut sealed = Vec::with_capacity(BLOB_OVERHEAD + plaintext.len());
    sealed.extend_from_slice(BLOB_MAGIC);
    sealed.push(BLOB_VERSION);
    sealed.extend_from_slice(&nonce);
    let aad = blob_aad(&sealed, id);
    let ciphertext = key
        .0
        .cipher()
        .encrypt(nonce_ref(&nonce), Payload { msg: plaintext, aad: &aad })
        .map_err(|_| BlobCryptoError::Encrypt)?;
    sealed.extend_from_slice(&ciphertext);
    Ok(sealed)
}

/// Decrypts a blob made by [`seal_blob`] with the same key and `id`.
pub(crate) fn open_blob(key: &BlobKey, id: &[u8; 16], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, BlobCryptoError> {
    if sealed.len() < BLOB_OVERHEAD || &sealed[..BLOB_MAGIC.len()] != BLOB_MAGIC || sealed[4] != BLOB_VERSION {
        return Err(BlobCryptoError::Format);
    }
    let (header, ciphertext) = sealed.split_at(BLOB_HEADER_LEN);
    let aad = blob_aad(header, id);
    key.0
        .cipher()
        .decrypt(nonce_ref(&header[BLOB_MAGIC.len() + 1..]), Payload { msg: ciphertext, aad: &aad })
        .map(Zeroizing::new)
        .map_err(|_| BlobCryptoError::Authentication)
}

fn blob_aad(header: &[u8], id: &[u8; 16]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(header.len() + id.len());
    aad.extend_from_slice(header);
    aad.extend_from_slice(id);
    aad
}

/// `N` fresh bytes from the operating system's CSPRNG, for salts and
/// nonces. The buffer starts uninitialised rather than zeroed, so no
/// constant value can ever reach a salt or nonce: either every byte comes
/// from the CSPRNG or the caller gets an error.
fn random_array<const N: usize>() -> Result<[u8; N], getrandom::Error> {
    let mut buffer = [const { MaybeUninit::<u8>::uninit() }; N];
    let filled = getrandom::fill_uninit(&mut buffer)?;
    // `fill_uninit` returns the whole buffer, so this cannot fail.
    <[u8; N]>::try_from(&*filled).map_err(|_| getrandom::Error::UNEXPECTED)
}

/// Borrows `nonce_bytes` as a fixed-size AEAD nonce reference. Every call
/// site passes a slice of exactly `NONCE_LEN` bytes, sliced at constant
/// offsets after the total length was checked.
fn nonce_ref(nonce_bytes: &[u8]) -> &XNonce {
    nonce_bytes.try_into().expect("nonce is always NONCE_LEN bytes")
}

/// Argon2id of `password`. Its working memory (64 MiB with the recommended
/// parameters) is ours and wiped afterwards: the crate's own
/// `hash_password_into` frees it unwiped.
fn derive_key(password: &str, salt: &[u8], params: Params) -> Result<SecretKey, DatabaseError> {
    let mut memory = Zeroizing::new(vec![Block::default(); params.block_count()]);
    let mut key = SecretKey::zeroed();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into_with_memory(password.as_bytes(), salt, key.0.as_mut_slice(), memory.as_mut_slice())
        .map_err(|_| DatabaseError::KeyDerivation)?;
    Ok(key)
}

/// Cheap parameters so tests that create databases stay fast.
#[cfg(test)]
pub(crate) const TEST_KDF: KdfParams = KdfParams { m_cost_kib: 64, t_cost: 1, p_cost: 1 };

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: u32 = 7;

    fn sealed_with(password: &str, plaintext: &[u8]) -> Vec<u8> {
        let key = DatabaseKey::create(password, TEST_KDF).unwrap();
        seal(&key, SCHEMA, plaintext).unwrap()
    }

    fn open_test(password: &str, sealed: &[u8]) -> Result<Opened, DatabaseError> {
        open(password, sealed, SCHEMA, TEST_KDF)
    }

    fn open_plaintext(password: &str, sealed: &[u8]) -> Result<Vec<u8>, DatabaseError> {
        let opened = open_test(password, sealed)?;
        assert_eq!(opened.schema_version, SCHEMA);
        Ok(opened.plaintext.to_vec())
    }

    /// A copy with the key's own key block opens without the password;
    /// one with another key block (an earlier password) is refused before
    /// anything is decrypted, and a damaged payload is told as damage.
    #[test]
    fn a_file_with_the_keys_own_key_block_opens_with_the_key_alone() {
        let key = DatabaseKey::create("pw", TEST_KDF).unwrap();
        let mut sealed = seal(&key, SCHEMA, b"content").unwrap();

        let (schema, plaintext) = open_with_key(&key, &sealed, SCHEMA).unwrap();
        assert_eq!((schema, plaintext.as_slice()), (SCHEMA, b"content".as_slice()));

        let other = DatabaseKey::create("pw", TEST_KDF).unwrap();
        assert!(matches!(open_with_key(&other, &sealed, SCHEMA), Err(DatabaseError::WrongPassword)));
        assert!(matches!(
            open_with_key(&key, &sealed, SCHEMA - 1),
            Err(DatabaseError::UnsupportedVersion(FormatVersion::Schema(SCHEMA)))
        ));
        *sealed.last_mut().unwrap() ^= 1;
        assert!(matches!(open_with_key(&key, &sealed, SCHEMA), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    /// Writes a fresh header check after a deliberate change to the key
    /// block, so the change reaches the code behind the check.
    fn fix_header_check(sealed: &mut [u8]) {
        let check = header_check(&sealed[..WRAPPED_END]);
        sealed[WRAPPED_END..KEY_BLOCK_END].copy_from_slice(&check);
    }

    /// One buffer of exactly the file's size, never grown (which would
    /// copy it, leaving an unwiped plaintext copy behind), and still the
    /// envelope `open` reads.
    #[test]
    fn sealing_allocates_one_buffer_of_the_files_size() {
        let key = DatabaseKey::create("pw", TEST_KDF).unwrap();
        for len in [0, 1, 4096, 1 << 20] {
            let plaintext = vec![0x5a; len];

            let sealed = seal(&key, SCHEMA, &plaintext).unwrap();

            assert_eq!(sealed.len(), HEADER_LEN + len + TAG_LEN, "{len}");
            assert_eq!(sealed.capacity(), sealed.len(), "{len}");
            assert_eq!(open_plaintext("pw", &sealed).unwrap(), plaintext, "{len}");
            if len > 64 {
                assert!(!sealed.windows(64).any(|window| window == &plaintext[..64]), "encrypted: {len}");
            }
        }
    }

    fn data_key_of(key: &DatabaseKey) -> [u8; KEY_LEN] {
        *key.data_key.0
    }

    #[test]
    fn layout_constants_match_the_documented_offsets() {
        assert_eq!(WRAP_AAD_END, 34);
        assert_eq!(WRAPPED_END, 106);
        assert_eq!(KEY_BLOCK_END, 122);
        assert_eq!(HEADER_LEN, 150);
    }

    #[test]
    fn seal_then_open_round_trips() {
        let sealed = sealed_with("correct horse", b"hello kontofux");
        assert_eq!(open_plaintext("correct horse", &sealed).unwrap(), b"hello kontofux");
    }

    #[test]
    fn opening_returns_a_key_that_can_seal_again_without_the_password() {
        let sealed = sealed_with("correct horse", b"first");
        let key = open_test("correct horse", &sealed).unwrap().key;

        let resealed = seal(&key, SCHEMA, b"second").unwrap();

        assert_eq!(open_plaintext("correct horse", &resealed).unwrap(), b"second");
        assert_eq!(&sealed[..KEY_BLOCK_END], &resealed[..KEY_BLOCK_END], "key block is reused unchanged");
    }

    #[test]
    fn a_rekeyed_database_opens_with_the_new_password_only() {
        let key = DatabaseKey::create("old password", TEST_KDF).unwrap();

        let rekeyed = key.rekey("old password", "new password", TEST_KDF).unwrap();
        let sealed = seal(&rekeyed, SCHEMA, b"data").unwrap();

        assert_eq!(open_plaintext("new password", &sealed).unwrap(), b"data");
        assert!(matches!(open_plaintext("old password", &sealed), Err(DatabaseError::WrongPassword)));
    }

    #[test]
    fn a_password_change_replaces_the_data_key() {
        // An old copy of the file and the old password give the old data
        // key; it must open nothing written after the change.
        let old_file = sealed_with("old", b"before");
        let old_key = open_test("old", &old_file).unwrap().key;

        let new_key = old_key.rekey("old", "new", TEST_KDF).unwrap();
        let new_file = seal(&new_key, SCHEMA, b"after").unwrap();

        assert_ne!(data_key_of(&old_key), data_key_of(&new_key));
        let mut forged = new_file.clone();
        forged[PREFIX_LEN..KEY_BLOCK_END].copy_from_slice(&old_key.key_block);
        assert!(matches!(open_plaintext("old", &forged), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn rekeying_needs_the_current_password() {
        let key = DatabaseKey::create("old", TEST_KDF).unwrap();
        assert!(matches!(key.rekey("guess", "new", TEST_KDF), Err(DatabaseError::WrongPassword)));
    }

    #[test]
    fn rekeying_raises_the_kdf_parameters_to_the_minimum() {
        let weak = KdfParams { m_cost_kib: 32, t_cost: 1, p_cost: 1 };
        let key = DatabaseKey::create("old", weak).unwrap();

        let rekeyed = key.rekey("old", "new", TEST_KDF).unwrap();

        assert_eq!(rekeyed.kdf_params(), TEST_KDF);
        let stronger = KdfParams { t_cost: 2, ..TEST_KDF };
        let kept = DatabaseKey::create("old", stronger).unwrap().rekey("old", "new", TEST_KDF).unwrap();
        assert_eq!(kept.kdf_params(), stronger, "never lowered");
    }

    #[test]
    fn opening_a_file_with_weak_kdf_parameters_upgrades_the_key() {
        let weak = KdfParams { m_cost_kib: 32, t_cost: 1, p_cost: 1 };
        let sealed = seal(&DatabaseKey::create("pw", weak).unwrap(), SCHEMA, b"data").unwrap();

        let opened = open_test("pw", &sealed).unwrap();

        assert!(opened.kdf_upgraded);
        assert_eq!(opened.key.kdf_params(), TEST_KDF);
        let resealed = seal(&opened.key, SCHEMA, b"data").unwrap();
        assert_eq!(open_plaintext("pw", &resealed).unwrap(), b"data");
        assert!(!open_test("pw", &resealed).unwrap().kdf_upgraded);
    }

    #[test]
    fn every_save_uses_a_fresh_payload_nonce() {
        let key = DatabaseKey::create("pw", TEST_KDF).unwrap();
        let a = seal(&key, SCHEMA, b"same").unwrap();
        let b = seal(&key, SCHEMA, b"same").unwrap();
        assert_ne!(payload_nonce(&a), payload_nonce(&b));
        assert_ne!(a, b);
    }

    #[test]
    fn two_wraps_use_different_salts_and_wrap_nonces() {
        let a = DatabaseKey::create("same password", TEST_KDF).unwrap();
        let b = DatabaseKey::create("same password", TEST_KDF).unwrap();
        let salt = |key: &DatabaseKey| key.key_block[SALT_AT - PREFIX_LEN..WRAP_AAD_END - PREFIX_LEN].to_vec();
        let wrap_nonce = |key: &DatabaseKey| {
            key.key_block[WRAP_AAD_END - PREFIX_LEN..WRAP_AAD_END - PREFIX_LEN + NONCE_LEN].to_vec()
        };
        assert_ne!(salt(&a), salt(&b));
        assert_ne!(wrap_nonce(&a), wrap_nonce(&b));
    }

    #[test]
    fn every_blob_seal_uses_a_fresh_nonce() {
        let key = BlobKey::from_bytes(&[3; KEY_LEN]);
        let a = seal_blob(&key, &[1; 16], b"same").unwrap();
        let b = seal_blob(&key, &[1; 16], b"same").unwrap();
        assert_ne!(a[BLOB_MAGIC.len() + 1..BLOB_HEADER_LEN], b[BLOB_MAGIC.len() + 1..BLOB_HEADER_LEN]);
    }

    #[test]
    fn random_arrays_are_not_constant() {
        let a: [u8; NONCE_LEN] = random_array().unwrap();
        let b: [u8; NONCE_LEN] = random_array().unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn wrong_password_is_reported_as_such() {
        let sealed = sealed_with("correct horse", b"hello");
        assert!(matches!(open_plaintext("wrong", &sealed), Err(DatabaseError::WrongPassword)));
    }

    #[test]
    fn damaged_payload_is_reported_as_corruption_not_as_wrong_password() {
        let mut sealed = sealed_with("correct horse", b"hello kontofux");
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(matches!(open_plaintext("correct horse", &sealed), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn the_schema_version_is_authenticated() {
        let mut sealed = sealed_with("correct horse", b"hello");
        sealed[KEY_BLOCK_END] = 6; // claim an older schema
        assert!(matches!(open_plaintext("correct horse", &sealed), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn a_damaged_key_block_is_reported_as_damage_not_as_a_wrong_password() {
        let original = sealed_with("correct horse", b"hello");
        for offset in PREFIX_LEN..KEY_BLOCK_END {
            let mut sealed = original.clone();
            sealed[offset] ^= 1;
            assert!(
                matches!(open_plaintext("correct horse", &sealed), Err(DatabaseError::Corrupted(Corruption::Header))),
                "offset {offset}"
            );
        }
    }

    #[test]
    fn the_key_block_is_authenticated_behind_the_header_check() {
        // A deliberate change with a recomputed check: salt and wrap nonce
        // are bound to the wrapped key, the wrapped key to the KEK.
        let original = sealed_with("correct horse", b"hello");
        for offset in [SALT_AT, WRAP_AAD_END, WRAP_AAD_END + NONCE_LEN, WRAPPED_END - 1] {
            let mut sealed = original.clone();
            sealed[offset] ^= 1;
            fix_header_check(&mut sealed);
            assert!(matches!(open_plaintext("correct horse", &sealed), Err(DatabaseError::WrongPassword)), "{offset}");
        }
    }

    #[test]
    fn in_range_changes_of_the_kdf_parameters_are_detected() {
        let original =
            seal(&DatabaseKey::create("pw", KdfParams { t_cost: 2, ..TEST_KDF }).unwrap(), SCHEMA, b"x").unwrap();
        for (offset, value) in [(KDF_PARAMS_AT, 128u32), (KDF_PARAMS_AT + 4, 1), (KDF_PARAMS_AT + 8, 2)] {
            let mut sealed = original.clone();
            sealed[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            fix_header_check(&mut sealed);
            assert!(matches!(open_plaintext("pw", &sealed), Err(DatabaseError::WrongPassword)), "{offset}");
        }
    }

    #[test]
    fn the_payload_nonce_is_authenticated() {
        let mut sealed = sealed_with("pw", b"hello");
        sealed[PAYLOAD_NONCE_AT] ^= 1;
        assert!(matches!(open_plaintext("pw", &sealed), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn a_key_block_of_another_database_with_the_same_password_does_not_open_the_payload() {
        let mut sealed = sealed_with("pw", b"hello");
        let other = sealed_with("pw", b"other");
        sealed[PREFIX_LEN..KEY_BLOCK_END].copy_from_slice(&other[PREFIX_LEN..KEY_BLOCK_END]);
        assert!(matches!(open_plaintext("pw", &sealed), Err(DatabaseError::Corrupted(Corruption::Payload))));
    }

    #[test]
    fn database_and_blob_ciphertexts_are_not_interchangeable() {
        let key = BlobKey::from_bytes(&[3; KEY_LEN]);
        let id = [1; 16];
        let blob = seal_blob(&key, &id, b"statement").unwrap();
        let database = sealed_with("pw", b"database");
        assert_eq!(open_blob(&key, &id, &database), Err(BlobCryptoError::Format));
        assert!(matches!(open_test("pw", &blob), Err(DatabaseError::NotADatabase)));

        // Even with the database payload framed as a blob under its key.
        let opened = open_test("pw", &database).unwrap().key;
        let mut framed = b"KFXB\x01".to_vec();
        framed.extend_from_slice(&database[PAYLOAD_NONCE_AT..]);
        let as_blob_key = BlobKey::from_bytes(&data_key_of(&opened));
        assert_eq!(open_blob(&as_blob_key, &id, &framed), Err(BlobCryptoError::Authentication));
    }

    #[test]
    fn blobs_open_only_with_their_own_key_and_id() {
        let key = BlobKey::from_bytes(&[3; KEY_LEN]);
        let blob = seal_blob(&key, &[1; 16], b"statement").unwrap();
        assert_eq!(open_blob(&key, &[1; 16], &blob).unwrap().as_slice(), b"statement");
        assert_eq!(
            open_blob(&BlobKey::from_bytes(&[4; KEY_LEN]), &[1; 16], &blob),
            Err(BlobCryptoError::Authentication)
        );
        assert_eq!(open_blob(&key, &[2; 16], &blob), Err(BlobCryptoError::Authentication));
    }

    #[test]
    fn newer_schema_versions_are_refused_before_deriving_any_key() {
        let mut sealed = sealed_with("pw", b"hello");
        sealed[KEY_BLOCK_END..PAYLOAD_NONCE_AT].copy_from_slice(&(SCHEMA + 1).to_le_bytes());
        // Also make the KDF parameters absurd: the version check must win.
        sealed[KDF_PARAMS_AT..KDF_PARAMS_AT + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        fix_header_check(&mut sealed);
        assert!(matches!(
            open_test("pw", &sealed),
            Err(DatabaseError::UnsupportedVersion(FormatVersion::Schema(v))) if v == SCHEMA + 1
        ));
    }

    #[test]
    fn newer_envelope_versions_are_refused() {
        let mut sealed = sealed_with("pw", b"hello");
        sealed[4] = ENVELOPE_CURRENT + 1;
        assert!(matches!(
            open_test("pw", &sealed),
            Err(DatabaseError::UnsupportedVersion(FormatVersion::Envelope(v))) if v == ENVELOPE_CURRENT + 1
        ));
    }

    #[test]
    fn kdf_parameters_from_the_file_are_bounded() {
        let original = sealed_with("pw", b"hello");
        for (offset, value) in [
            (KDF_PARAMS_AT, KdfParams::MAX_M_COST_KIB + 1),
            (KDF_PARAMS_AT + 4, KdfParams::MAX_T_COST + 1),
            (KDF_PARAMS_AT + 8, KdfParams::MAX_P_COST + 1),
            (KDF_PARAMS_AT + 4, 0),
        ] {
            let mut sealed = original.clone();
            sealed[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            fix_header_check(&mut sealed);
            assert!(
                matches!(open_test("pw", &sealed), Err(DatabaseError::Corrupted(Corruption::KdfParameters))),
                "offset {offset} value {value}"
            );
        }
    }

    #[test]
    fn recommended_parameters_are_within_the_bounds() {
        assert!(KdfParams::RECOMMENDED.to_argon2().is_some());
        // See RECOMMENDED: a change needs the backups to know it first.
        assert_eq!(
            (KdfParams::RECOMMENDED.m_cost_kib, KdfParams::RECOMMENDED.t_cost, KdfParams::RECOMMENDED.p_cost),
            (64 * 1024, 3, 4)
        );
    }

    #[test]
    fn invalid_parameters_of_our_own_are_a_key_derivation_error_not_damage() {
        let invalid = KdfParams { t_cost: 0, ..TEST_KDF };
        assert!(matches!(DatabaseKey::create("pw", invalid), Err(DatabaseError::KeyDerivation)));
    }

    #[test]
    fn rejects_files_that_are_not_databases_or_truncated() {
        assert!(matches!(open_test("pw", b""), Err(DatabaseError::NotADatabase)));
        assert!(matches!(open_test("pw", b"XFX1\x02rest"), Err(DatabaseError::NotADatabase)));
        assert!(matches!(open_test("pw", b"KFX1\x00"), Err(DatabaseError::NotADatabase)));
        let sealed = sealed_with("pw", b"hello");
        assert!(matches!(open_test("pw", &sealed[..HEADER_LEN]), Err(DatabaseError::Corrupted(Corruption::Truncated))));
    }

    #[test]
    fn keys_reveal_nothing_in_debug_output() {
        let key = DatabaseKey::create("pw", TEST_KDF).unwrap();
        assert_eq!(format!("{key:?}"), "DatabaseKey { .. }");
        assert_eq!(format!("{:?}", BlobKey::from_bytes(&[9; KEY_LEN])), "BlobKey(<redacted>)");
    }

    #[test]
    fn blob_keys_round_trip_through_the_encoding() {
        let key = BlobKey::from_bytes(&[0x5A; KEY_LEN]);
        let encoded = postcard::to_stdvec(&key).unwrap();
        assert_eq!(encoded, [0x5A; KEY_LEN]);
        assert_eq!(postcard::from_bytes::<BlobKey>(&encoded).unwrap(), key);
    }

    /// Fails to compile if the AEAD crate loses its `zeroize` feature, which
    /// makes the cipher wipe its copy of the key on drop.
    #[test]
    fn the_aead_wipes_its_key_copy() {
        fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<XChaCha20Poly1305>();
        assert_zeroize_on_drop::<SecretKey>();
    }
}
