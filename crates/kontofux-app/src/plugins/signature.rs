/* signature.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Who signed a plugin, and whether Kontofux trusts them.
//!
//! A bundle carries its signer's minisign public key and the signature
//! minisign made of the manifest ([`super::bundle`]). [`verify`] checks the
//! signature with that key over the manifest's raw bytes, before anything
//! parses them. Only legacy (not pre-hashed) Ed25519 signatures are
//! refused; minisign's default (pre-hashed Ed25519) and its post-quantum
//! SLH-DSA are accepted.
//!
//! **The signer is the SHA-256 of the carried public key** ([`SignerId`]):
//! the 8-byte key id minisign shows is chosen by whoever makes the key, so
//! anyone can copy it. It is shown only beside the fingerprint, as "key id
//! (unverified)" ([`key_id_text`]), never on its own and never compared.
//!
//! A signer is trusted if it is the project's ([`PROJECT_PUBLIC_KEY`],
//! built in) or a developer's the user added (`TrustedKey` in the encrypted
//! database). A bundle of any other signer is listed only by its file name
//! and fingerprint; its manifest is never parsed.

use base64ct::{Base64, Encoding};
use kontofux_core::plugin::SignerId;
use kontofux_core::PluginRegistry;
use sha2::{Digest, Sha256};

use super::bundle::{BundleHead, PUBLIC_KEY_LEN};

/// **PLACEHOLDER: no project key is built in yet.** The project's plugin
/// signing key, as the second line of its `minisign.pub` file (the base64
/// line starting with `RW`). Until the project's maintainer sets it, no
/// signer is trusted by default: plugins run only from developers the user
/// trusts, and unsigned ones only in dev mode. How to set it:
/// `docs/releasing.md`, "The plugin signing key". The private key never
/// enters this repository.
pub const PROJECT_PUBLIC_KEY: Option<&str> = None;

/// The signer recorded for an unsigned bundle, which only dev mode reads
/// (no public key hashes to all zeros).
pub const UNSIGNED_SIGNER: SignerId = SignerId::from_bytes([0; 32]);

/// Who signed a bundle, as its verified signature shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signer {
    /// A minisign key: its identity, and the key id it names (unverified).
    Key { signer: SignerId, key_id: [u8; 8] },
    /// No signature.
    Unsigned,
}

impl Signer {
    /// The signer's identity: [`UNSIGNED_SIGNER`] for an unsigned bundle.
    pub fn id(&self) -> SignerId {
        match self {
            Signer::Key { signer, .. } => *signer,
            Signer::Unsigned => UNSIGNED_SIGNER,
        }
    }
}

/// Why a bundle's signature doesn't hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    /// The public key is not a minisign key of a supported algorithm.
    BadKey,
    /// The signature file is not a minisign signature.
    Malformed,
    /// The signature is not the key's signature of the manifest.
    Invalid,
}

impl std::fmt::Display for SignatureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SignatureError::BadKey => "the plugin's public key is not a supported minisign key",
            SignatureError::Malformed => "the plugin's signature is not a minisign signature",
            SignatureError::Invalid => "the plugin's signature doesn't match its manifest",
        })
    }
}

impl std::error::Error for SignatureError {}

/// The identity of the signer with the public key `key` (decoded).
pub fn signer_of(key: &[u8; PUBLIC_KEY_LEN]) -> SignerId {
    SignerId::from_bytes(Sha256::digest(key).into())
}

/// Checks the signature of `head`'s manifest with the public key it
/// carries; says who signed it. An unsigned bundle is
/// [`Signer::Unsigned`] (only dev mode reads it further).
pub fn verify(head: &BundleHead) -> Result<Signer, SignatureError> {
    let (Some(key), Some(signature)) = (&head.public_key, &head.signature) else {
        // The reader admits only both or neither.
        return Ok(Signer::Unsigned);
    };
    let public_key =
        minisign_verify::PublicKey::from_base64(&Base64::encode_string(key)).map_err(|_| SignatureError::BadKey)?;
    let signature = minisign_verify::Signature::decode(signature).map_err(|_| SignatureError::Malformed)?;
    public_key.verify(&head.manifest, &signature, false).map_err(|_| SignatureError::Invalid)?;
    let key_id = <[u8; 8]>::try_from(&key[2..10]).expect("a key holds its id");
    Ok(Signer::Key { signer: signer_of(key), key_id })
}

/// A minisign public key from its base64 line (the second line of a
/// `minisign.pub` file), decoded; `None` if it isn't one minisign-verify
/// accepts.
pub fn decode_public_key(line: &str) -> Option<[u8; PUBLIC_KEY_LEN]> {
    let line = line.trim();
    minisign_verify::PublicKey::from_base64(line).ok()?;
    let bytes = Base64::decode_vec(line).ok()?;
    <[u8; PUBLIC_KEY_LEN]>::try_from(bytes.as_slice()).ok()
}

/// A signer's fingerprint for people to compare: the 64 hex digits of its
/// identity in groups of four.
pub fn fingerprint_text(signer: &SignerId) -> String {
    let hex: Vec<String> = signer.as_bytes().chunks(2).map(|pair| format!("{:02x}{:02x}", pair[0], pair[1])).collect();
    hex.join(" ")
}

/// The key id a minisign key names, as minisign shows it. Anyone can make
/// a key with any id: show it only as "key id (unverified)", beside the
/// fingerprint.
pub fn key_id_text(key_id: &[u8; 8]) -> String {
    format!("{:016X}", u64::from_le_bytes(*key_id))
}

/// How far Kontofux trusts a signer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// The project's own key, built in.
    Project,
    /// A developer's key the user trusts, under the user's name for it.
    Developer(String),
    /// A key nobody vouched for: the bundle's manifest isn't read.
    Untrusted,
    /// No signature: readable only in dev mode.
    Unsigned,
}

/// The signers trusted without the user's say: the project's key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustRoots {
    project: Vec<SignerId>,
}

impl TrustRoots {
    /// The key built into this version ([`PROJECT_PUBLIC_KEY`]; none while
    /// it is the placeholder).
    pub fn built_in() -> Self {
        let project = PROJECT_PUBLIC_KEY.and_then(decode_public_key).map(|key| signer_of(&key));
        Self { project: project.into_iter().collect() }
    }

    /// Trust roots of these project signers (tests).
    #[cfg(test)]
    pub(crate) fn of(project: Vec<SignerId>) -> Self {
        Self { project }
    }

    /// How far `signer` is trusted, by these roots and the user's trusted
    /// developers in `registry`.
    pub fn trust(&self, signer: &Signer, registry: &PluginRegistry) -> Trust {
        let Signer::Key { signer, .. } = signer else {
            return Trust::Unsigned;
        };
        if self.project.contains(signer) {
            return Trust::Project;
        }
        match registry.trusted_keys().iter().find(|key| key.signer == *signer) {
            Some(key) => Trust::Developer(key.name.clone()),
            None => Trust::Untrusted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bundle::{pack, read_head};
    use super::super::test_bundles::TestKey;
    use super::*;
    use kontofux_core::{Database, TrustedKey};
    use std::io::Cursor;

    fn head(bytes: &[u8]) -> BundleHead {
        read_head(&mut Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn a_bundle_signed_by_its_carried_key_verifies() {
        let key = TestKey::new();
        let bundle = head(&key.bundle(b"id = \"demo\"", b"code"));
        assert_eq!(verify(&bundle), Ok(Signer::Key { signer: key.signer(), key_id: key.key_id() }));
        assert_eq!(key.signer(), signer_of(&key.public_key()));
    }

    /// The signature covers exactly the manifest's bytes.
    #[test]
    fn a_signature_over_other_bytes_is_refused() {
        let key = TestKey::new();
        let signature = key.sign(b"id = \"demo\"");
        let other = pack(Some(&key.public_key()), b"id = \"demo2\"", Some(&signature), b"code");
        assert_eq!(verify(&head(&other)), Err(SignatureError::Invalid));

        let mut tampered = key.bundle(b"id = \"demo\"", b"code");
        let at = tampered.windows(4).position(|window| window == b"demo").unwrap();
        tampered[at] = b'D';
        assert_eq!(verify(&head(&tampered)), Err(SignatureError::Invalid));
    }

    /// Another key's signature never verifies with the carried key, even
    /// if it copies the key id.
    #[test]
    fn a_signature_of_another_key_is_refused_even_with_a_copied_key_id() {
        let signer = TestKey::new();
        let impostor = TestKey::with_key_id(signer.key_id());
        let signature = impostor.sign(b"id = \"demo\"");
        let bundle = pack(Some(&signer.public_key()), b"id = \"demo\"", Some(&signature), b"code");
        assert_eq!(verify(&head(&bundle)), Err(SignatureError::Invalid));
        // The impostor's own key verifies, but is another signer.
        let own = pack(Some(&impostor.public_key()), b"id = \"demo\"", Some(&signature), b"code");
        let verified = verify(&head(&own)).unwrap();
        assert_ne!(verified.id(), signer.signer());
        assert_eq!(verified, Signer::Key { signer: impostor.signer(), key_id: signer.key_id() });
    }

    #[test]
    fn the_trusted_comment_is_covered_too() {
        let key = TestKey::new();
        let signature = key.sign(b"m").replace("trusted comment: test", "trusted comment: tset");
        let bundle = pack(Some(&key.public_key()), b"m", Some(&signature), b"code");
        assert_eq!(verify(&head(&bundle)), Err(SignatureError::Invalid));
    }

    #[test]
    fn legacy_signatures_and_garbage_are_refused() {
        let key = TestKey::new();
        let legacy = key.sign_legacy(b"m");
        let bundle = pack(Some(&key.public_key()), b"m", Some(&legacy), b"c");
        assert_eq!(verify(&head(&bundle)), Err(SignatureError::Invalid));
        let garbage = pack(Some(&key.public_key()), b"m", Some("not a signature"), b"c");
        assert_eq!(verify(&head(&garbage)), Err(SignatureError::Malformed));
        let mut bad_key = key.public_key();
        bad_key[0] = b'X';
        let bundle = pack(Some(&bad_key), b"m", Some(&key.sign(b"m")), b"c");
        assert_eq!(verify(&head(&bundle)), Err(SignatureError::BadKey));
    }

    #[test]
    fn an_unsigned_bundle_is_the_unsigned_signer() {
        let bundle = head(&pack(None, b"m", None, b"c"));
        assert_eq!(verify(&bundle), Ok(Signer::Unsigned));
        assert_eq!(Signer::Unsigned.id(), UNSIGNED_SIGNER);
        assert_ne!(TestKey::new().signer(), UNSIGNED_SIGNER);
    }

    #[test]
    fn trust_comes_from_the_built_in_key_or_the_users_developers() {
        let project = TestKey::new();
        let developer = TestKey::new();
        let stranger = TestKey::new();
        let roots = TrustRoots::of(vec![project.signer()]);
        let mut database = Database::empty();
        database.trust_signer(TrustedKey { signer: developer.signer(), name: "Erika".into() });
        let registry = database.plugins();
        let signer = |key: &TestKey| Signer::Key { signer: key.signer(), key_id: key.key_id() };
        assert_eq!(roots.trust(&signer(&project), registry), Trust::Project);
        assert_eq!(roots.trust(&signer(&developer), registry), Trust::Developer("Erika".into()));
        assert_eq!(roots.trust(&signer(&stranger), registry), Trust::Untrusted);
        assert_eq!(roots.trust(&Signer::Unsigned, registry), Trust::Unsigned);
        // A copied key id makes no stranger trusted.
        let copy = Signer::Key { signer: stranger.signer(), key_id: project.key_id() };
        assert_eq!(roots.trust(&copy, registry), Trust::Untrusted);
    }

    /// The placeholder trusts nobody; a key the maintainer sets must be a
    /// valid minisign public key.
    #[test]
    fn the_built_in_project_key_is_none_or_a_valid_key() {
        match PROJECT_PUBLIC_KEY {
            None => assert_eq!(TrustRoots::built_in(), TrustRoots::default()),
            Some(line) => {
                let key = decode_public_key(line).expect("PROJECT_PUBLIC_KEY is a minisign public key");
                assert_eq!(TrustRoots::built_in(), TrustRoots::of(vec![signer_of(&key)]));
            }
        }
    }

    #[test]
    fn public_key_lines_decode_only_when_valid() {
        let key = TestKey::new();
        let line = Base64::encode_string(&key.public_key());
        assert_eq!(decode_public_key(&line), Some(key.public_key()));
        assert_eq!(decode_public_key(&format!(" {line}\n")), Some(key.public_key()));
        assert_eq!(decode_public_key(&line[..line.len() - 4]), None);
        assert_eq!(decode_public_key("RWQ"), None);
        assert_eq!(decode_public_key(""), None);
    }

    #[test]
    fn fingerprints_and_key_ids_are_shown_in_full() {
        let mut bytes = [0u8; 32];
        bytes[0] = 0xab;
        bytes[1] = 0x01;
        bytes[31] = 0xff;
        let text = fingerprint_text(&SignerId::from_bytes(bytes));
        assert_eq!(text.len(), 64 + 15);
        assert!(text.starts_with("ab01 0000 ") && text.ends_with(" 00ff"), "{text}");
        assert_eq!(key_id_text(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]), "EFCDAB8967452301");
    }
}
