/* bundle.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The container of a plugin, a `.kfxplugin` file:
//!
//! ```text
//! "KFXPLUG1"   8 bytes
//! format       1 byte, FORMAT
//! public key   u32 LE length (0 or 42), then the signer's minisign public key, decoded
//! manifest     u32 LE length (1 to 64 KiB), then the manifest (TOML), as signed
//! signature    u32 LE length (0, or 1 to 12 KiB), then the signature file minisign wrote for the manifest
//! code         u32 LE length (1 to 32 MiB), then the WebAssembly component
//! ```
//!
//! and nothing after it. An unsigned bundle (only for dev mode) has neither
//! a public key nor a signature. Reading is bounded part by part before
//! anything is allocated, and nothing inside a part is interpreted here:
//! the signature is checked over the manifest's raw bytes (see
//! `signature`) before the manifest is parsed, and the code is read only
//! to be handed to the plugin host, checked against the hash its manifest
//! names ([`read_code`]).

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use sha2::{Digest, Sha256};

/// What a bundle starts with.
pub const MAGIC: [u8; 8] = *b"KFXPLUG1";
/// The one container format.
pub const FORMAT: u8 = 1;
/// A minisign public key, decoded: algorithm (2 bytes), key id (8), key (32).
pub const PUBLIC_KEY_LEN: usize = 42;
/// Longest manifest, in bytes.
pub const MAX_MANIFEST_LEN: usize = 64 << 10;
/// Longest signature file, in bytes (a post-quantum SLH-DSA signature of
/// minisign takes about 10.5 KiB).
pub const MAX_SIGNATURE_LEN: usize = 12 << 10;
/// Largest code, in bytes.
pub const MAX_CODE_LEN: usize = 32 << 20;

/// A part of a bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    PublicKey,
    Manifest,
    Signature,
    Code,
}

/// Why a file is not a readable bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleError {
    /// It doesn't start like a bundle.
    NotABundle,
    /// A bundle of a container format this version doesn't know.
    UnknownFormat(u8),
    /// A part is longer than its limit (or empty where it can't be).
    BadLength(Part),
    /// A public key without a signature, or a signature without a key.
    HalfSigned,
    /// The signature file is not text.
    SignatureNotText,
    /// The file ends inside a part.
    Truncated,
    /// Bytes follow the code.
    TrailingBytes,
    /// The code is not the one the manifest names.
    CodeChanged,
    /// The file couldn't be read.
    Io(io::ErrorKind),
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BundleError::NotABundle => f.write_str("not a Kontofux plugin"),
            BundleError::UnknownFormat(format) => write!(f, "a plugin of an unknown format ({format})"),
            BundleError::BadLength(part) => write!(f, "the plugin's {part:?} part has an invalid length"),
            BundleError::HalfSigned => f.write_str("the plugin has a public key or a signature, but not both"),
            BundleError::SignatureNotText => f.write_str("the plugin's signature is not text"),
            BundleError::Truncated => f.write_str("the plugin file is cut short"),
            BundleError::TrailingBytes => f.write_str("the plugin file has data after its end"),
            BundleError::CodeChanged => f.write_str("the plugin's code is not the one its manifest names"),
            BundleError::Io(kind) => write!(f, "the plugin file can't be read: {kind}"),
        }
    }
}

impl std::error::Error for BundleError {}

impl From<io::Error> for BundleError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => BundleError::Truncated,
            kind => BundleError::Io(kind),
        }
    }
}

/// What a bundle holds besides its code, as raw bytes: nothing of it is
/// checked or parsed yet.
#[derive(Clone, PartialEq, Eq)]
pub struct BundleHead {
    /// The signer's public key, if it is signed.
    pub(crate) public_key: Option<[u8; PUBLIC_KEY_LEN]>,
    /// The manifest as it was signed.
    pub(crate) manifest: Vec<u8>,
    /// The minisign signature file of the manifest, if it is signed.
    pub(crate) signature: Option<String>,
    /// Where the code starts in the file, and its length.
    code_offset: u64,
    code_len: u32,
}

impl fmt::Debug for BundleHead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BundleHead")
            .field("signed", &self.public_key.is_some())
            .field("manifest_len", &self.manifest.len())
            .field("code_len", &self.code_len)
            .finish()
    }
}

impl BundleHead {
    /// The SHA-256 of the manifest's bytes: what an approval holds, and
    /// (since the manifest names its code's hash) the bundle's identity.
    pub fn manifest_hash(&self) -> [u8; 32] {
        Sha256::digest(&self.manifest).into()
    }

    /// The manifest's bytes, as signed (parse them only once the
    /// signature held, `super::signature::verify`).
    pub fn manifest(&self) -> &[u8] {
        &self.manifest
    }

    /// The code's length in bytes.
    pub fn code_len(&self) -> usize {
        self.code_len as usize
    }

    /// A head of these parts, also one no reader produces (tests of what
    /// reads heads).
    #[cfg(test)]
    pub(crate) fn for_test(public_key: Option<[u8; PUBLIC_KEY_LEN]>, manifest: &[u8], signature: Option<&str>) -> Self {
        BundleHead {
            public_key,
            manifest: manifest.to_vec(),
            signature: signature.map(str::to_owned),
            code_offset: 0,
            code_len: 1,
        }
    }
}

/// Reads a part's length and checks it against `min..=max`.
fn read_len(reader: &mut impl Read, part: Part, min: usize, max: usize) -> Result<usize, BundleError> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    let len = u32::from_le_bytes(bytes) as usize;
    if len < min || len > max {
        return Err(BundleError::BadLength(part));
    }
    Ok(len)
}

/// Reads a part of at most `max` bytes (`allow_empty`: or none).
fn read_part(reader: &mut impl Read, part: Part, max: usize, allow_empty: bool) -> Result<Vec<u8>, BundleError> {
    let len = read_len(reader, part, usize::from(!allow_empty), max)?;
    let mut bytes = vec![0u8; len];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Reads the head of the bundle `reader` holds (at its start), checking its
/// layout and every part's length, and that the code fills the rest of the
/// file exactly. The code itself is skipped.
pub fn read_head(reader: &mut (impl Read + Seek)) -> Result<BundleHead, BundleError> {
    let mut start = [0u8; MAGIC.len() + 1];
    reader.read_exact(&mut start).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => BundleError::NotABundle,
        kind => BundleError::Io(kind),
    })?;
    if start[..MAGIC.len()] != MAGIC {
        return Err(BundleError::NotABundle);
    }
    if start[MAGIC.len()] != FORMAT {
        return Err(BundleError::UnknownFormat(start[MAGIC.len()]));
    }
    let key = read_part(reader, Part::PublicKey, PUBLIC_KEY_LEN, true)?;
    let public_key = match key.len() {
        0 => None,
        PUBLIC_KEY_LEN => Some(<[u8; PUBLIC_KEY_LEN]>::try_from(key.as_slice()).expect("length checked")),
        _ => return Err(BundleError::BadLength(Part::PublicKey)),
    };
    let manifest = read_part(reader, Part::Manifest, MAX_MANIFEST_LEN, false)?;
    let signature = read_part(reader, Part::Signature, MAX_SIGNATURE_LEN, true)?;
    let signature = match (signature.is_empty(), public_key.is_some()) {
        (true, false) => None,
        (false, true) => Some(String::from_utf8(signature).map_err(|_| BundleError::SignatureNotText)?),
        _ => return Err(BundleError::HalfSigned),
    };
    let code_len = read_len(reader, Part::Code, 1, MAX_CODE_LEN)?;
    let code_offset = reader.stream_position()?;
    let end = reader.seek(SeekFrom::End(0))?;
    let expected_end = code_offset + code_len as u64;
    if end < expected_end {
        return Err(BundleError::Truncated);
    }
    if end > expected_end {
        return Err(BundleError::TrailingBytes);
    }
    let code_len = u32::try_from(code_len).expect("bounded by MAX_CODE_LEN");
    Ok(BundleHead { public_key, manifest, signature, code_offset, code_len })
}

/// Reads the code of the bundle whose head is `head` from `reader` (the same
/// file), and checks it is the code with the SHA-256 `expected` (the one the
/// verified manifest names): only then may it go to the plugin host.
pub fn read_code(
    reader: &mut (impl Read + Seek),
    head: &BundleHead,
    expected: &[u8; 32],
) -> Result<Vec<u8>, BundleError> {
    reader.seek(SeekFrom::Start(head.code_offset))?;
    let mut code = vec![0u8; head.code_len as usize];
    reader.read_exact(&mut code)?;
    // The file may have grown since its head was read.
    if reader.read(&mut [0u8; 1])? != 0 {
        return Err(BundleError::TrailingBytes);
    }
    let hash: [u8; 32] = Sha256::digest(&code).into();
    if hash != *expected {
        return Err(BundleError::CodeChanged);
    }
    Ok(code)
}

/// The bytes of a bundle of these parts, each within its bounds (what
/// [`read_head`] reads): a developer's `kontofux-plugin-dev pack`. An
/// unsigned bundle has neither a key nor a signature.
pub fn bundle_bytes(
    public_key: Option<&[u8; PUBLIC_KEY_LEN]>,
    manifest: &[u8],
    signature: Option<&str>,
    code: &[u8],
) -> Result<Vec<u8>, BundleError> {
    if public_key.is_some() != signature.is_some() {
        return Err(BundleError::HalfSigned);
    }
    if manifest.is_empty() || manifest.len() > MAX_MANIFEST_LEN {
        return Err(BundleError::BadLength(Part::Manifest));
    }
    if signature.is_some_and(|signature| signature.is_empty() || signature.len() > MAX_SIGNATURE_LEN) {
        return Err(BundleError::BadLength(Part::Signature));
    }
    if code.is_empty() || code.len() > MAX_CODE_LEN {
        return Err(BundleError::BadLength(Part::Code));
    }
    Ok(encode(public_key, manifest, signature, code))
}

/// The bytes of a bundle of these parts, unchecked.
fn encode(public_key: Option<&[u8; PUBLIC_KEY_LEN]>, manifest: &[u8], signature: Option<&str>, code: &[u8]) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    bytes.push(FORMAT);
    let mut part = |data: &[u8]| {
        // Every part is bounded far below 4 GiB (the callers check).
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
    };
    part(public_key.map_or(&[][..], |key| &key[..]));
    part(manifest);
    part(signature.map_or(&[][..], str::as_bytes));
    part(code);
    bytes
}

/// The bytes of a bundle made of these parts, also out of bounds: the
/// inverse of [`read_head`], for tests.
#[cfg(test)]
pub(crate) fn pack(
    public_key: Option<&[u8; PUBLIC_KEY_LEN]>,
    manifest: &[u8],
    signature: Option<&str>,
    code: &[u8],
) -> Vec<u8> {
    encode(public_key, manifest, signature, code)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const KEY: [u8; PUBLIC_KEY_LEN] = [7; PUBLIC_KEY_LEN];
    const SIGNATURE: &str = "untrusted comment: x\nRUQ=\ntrusted comment: y\nAA==\n";

    fn read(bytes: &[u8]) -> Result<BundleHead, BundleError> {
        read_head(&mut Cursor::new(bytes))
    }

    fn signed() -> Vec<u8> {
        pack(Some(&KEY), b"id = \"x\"", Some(SIGNATURE), b"\0asm")
    }

    #[test]
    fn a_signed_bundle_is_read_part_by_part() {
        let bytes = signed();
        let head = read(&bytes).unwrap();
        assert_eq!(head.public_key, Some(KEY));
        assert_eq!(head.manifest, b"id = \"x\"");
        assert_eq!(head.signature.as_deref(), Some(SIGNATURE));
        assert_eq!(head.code_len(), 4);
        assert_eq!(head.manifest_hash(), <[u8; 32]>::from(Sha256::digest(b"id = \"x\"")));
        let code_hash: [u8; 32] = Sha256::digest(b"\0asm").into();
        assert_eq!(read_code(&mut Cursor::new(&bytes), &head, &code_hash).unwrap(), b"\0asm");
    }

    #[test]
    fn an_unsigned_bundle_has_neither_key_nor_signature() {
        let head = read(&pack(None, b"m", None, b"c")).unwrap();
        assert_eq!((head.public_key, head.signature), (None, None));
        assert_eq!(read(&pack(Some(&KEY), b"m", None, b"c")), Err(BundleError::HalfSigned));
        assert_eq!(read(&pack(None, b"m", Some(SIGNATURE), b"c")), Err(BundleError::HalfSigned));
    }

    /// The code is handed out only if it is exactly the one the manifest
    /// names.
    #[test]
    fn tampered_code_is_never_handed_out() {
        let bytes = signed();
        let head = read(&bytes).unwrap();
        let named: [u8; 32] = Sha256::digest(b"\0asm").into();
        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(read_code(&mut Cursor::new(&tampered), &head, &named), Err(BundleError::CodeChanged));
        assert_eq!(read_code(&mut Cursor::new(&bytes), &head, &[0; 32]), Err(BundleError::CodeChanged));
        let mut grown = bytes.clone();
        grown.push(0);
        assert_eq!(read_code(&mut Cursor::new(&grown), &head, &named), Err(BundleError::TrailingBytes));
        assert_eq!(read_code(&mut Cursor::new(&bytes[..bytes.len() - 1]), &head, &named), Err(BundleError::Truncated));
    }

    #[test]
    fn only_a_known_start_and_format_are_read() {
        assert_eq!(read(b""), Err(BundleError::NotABundle));
        assert_eq!(read(b"KFXPLUG1"), Err(BundleError::NotABundle));
        let mut other = signed();
        other[7] = b'2';
        assert_eq!(read(&other), Err(BundleError::NotABundle));
        let mut format = signed();
        format[8] = 2;
        assert_eq!(read(&format), Err(BundleError::UnknownFormat(2)));
    }

    #[test]
    fn every_part_is_bounded_before_it_is_read() {
        let key41 = [0u8; PUBLIC_KEY_LEN - 1];
        let mut bad_key = MAGIC.to_vec();
        bad_key.push(FORMAT);
        bad_key.extend_from_slice(&41u32.to_le_bytes());
        bad_key.extend_from_slice(&key41);
        assert_eq!(read(&bad_key), Err(BundleError::BadLength(Part::PublicKey)));

        let manifest = vec![b'x'; MAX_MANIFEST_LEN];
        assert!(read(&pack(None, &manifest, None, b"c")).is_ok());
        let manifest = vec![b'x'; MAX_MANIFEST_LEN + 1];
        assert_eq!(read(&pack(None, &manifest, None, b"c")), Err(BundleError::BadLength(Part::Manifest)));
        assert_eq!(read(&pack(None, b"", None, b"c")), Err(BundleError::BadLength(Part::Manifest)));

        let signature = "s".repeat(MAX_SIGNATURE_LEN);
        assert!(read(&pack(Some(&KEY), b"m", Some(&signature), b"c")).is_ok());
        let signature = "s".repeat(MAX_SIGNATURE_LEN + 1);
        assert_eq!(read(&pack(Some(&KEY), b"m", Some(&signature), b"c")), Err(BundleError::BadLength(Part::Signature)));

        assert_eq!(read(&pack(None, b"m", None, b"")), Err(BundleError::BadLength(Part::Code)));
        let code = vec![0u8; MAX_CODE_LEN];
        assert_eq!(read(&pack(None, b"m", None, &code)).unwrap().code_len(), MAX_CODE_LEN);
        let code = vec![0u8; MAX_CODE_LEN + 1];
        assert_eq!(read(&pack(None, b"m", None, &code)), Err(BundleError::BadLength(Part::Code)));
    }

    /// A length that claims more than the file holds is refused without
    /// allocating it: only the 4 GiB a `u32` names at most is ever claimed,
    /// and every part's limit is far below.
    #[test]
    fn a_huge_claimed_length_allocates_nothing() {
        let mut bytes = MAGIC.to_vec();
        bytes.push(FORMAT);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read(&bytes), Err(BundleError::BadLength(Part::Manifest)));
    }

    #[test]
    fn the_code_fills_the_rest_of_the_file_exactly() {
        let bytes = signed();
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(read(&longer), Err(BundleError::TrailingBytes));
        for cut in [1, 4, 5, bytes.len() - 9] {
            assert!(
                matches!(read(&bytes[..bytes.len() - cut]), Err(BundleError::Truncated | BundleError::NotABundle)),
                "{cut}"
            );
        }
    }

    #[test]
    fn a_signature_must_be_text() {
        let mut bytes = MAGIC.to_vec();
        bytes.push(FORMAT);
        for part in [&KEY[..], b"m", &[0xff, 0xfe][..], b"c"] {
            bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
            bytes.extend_from_slice(part);
        }
        assert_eq!(read(&bytes), Err(BundleError::SignatureNotText));
    }

    #[test]
    fn the_debug_form_shows_no_content() {
        let debug = format!("{:?}", read(&signed()).unwrap());
        assert!(!debug.contains("id =") && debug.contains("signed: true"), "{debug}");
    }

    #[test]
    fn a_developer_s_bundle_is_packed_within_the_bounds() {
        let bytes = bundle_bytes(Some(&KEY), b"m", Some(SIGNATURE), b"c").unwrap();
        assert_eq!(bytes, pack(Some(&KEY), b"m", Some(SIGNATURE), b"c"));
        assert!(read(&bytes).is_ok());
        assert!(read(&bundle_bytes(None, b"m", None, b"c").unwrap()).is_ok());
        assert_eq!(bundle_bytes(Some(&KEY), b"m", None, b"c"), Err(BundleError::HalfSigned));
        assert_eq!(bundle_bytes(None, b"m", Some(SIGNATURE), b"c"), Err(BundleError::HalfSigned));
        assert_eq!(bundle_bytes(None, b"", None, b"c"), Err(BundleError::BadLength(Part::Manifest)));
        let manifest = vec![b'm'; MAX_MANIFEST_LEN + 1];
        assert_eq!(bundle_bytes(None, &manifest, None, b"c"), Err(BundleError::BadLength(Part::Manifest)));
        let signature = "s".repeat(MAX_SIGNATURE_LEN + 1);
        assert_eq!(
            bundle_bytes(Some(&KEY), b"m", Some(&signature), b"c"),
            Err(BundleError::BadLength(Part::Signature))
        );
        assert_eq!(bundle_bytes(None, b"m", None, b""), Err(BundleError::BadLength(Part::Code)));
    }
}
