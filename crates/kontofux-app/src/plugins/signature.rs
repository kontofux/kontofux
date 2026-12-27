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
//! SLH-DSA are accepted. The signature is bound to its purpose: its
//! trusted comment (which minisign signs too) must be exactly
//! `kontofux-plugin <id> <version>` of the manifest it signs
//! ([`Verified::signed_for`], checked once the manifest is parsed), so no
//! other file the key ever signed passes for a plugin.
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
use kontofux_core::plugin::{PluginId, PluginVersion, SignerId};
use kontofux_core::PluginRegistry;
use sha2::{Digest, Sha256};

use super::bundle::{BundleHead, PUBLIC_KEY_LEN};

/// The project's plugin signing key, as the second line of its
/// `kontofux-plugins.pub` file (the base64 line starting with `RW`):
/// plugins it signed are trusted without asking. Its fingerprint
/// ([`PROJECT_KEY_FINGERPRINT`]) is published with the release notes. The
/// private key never enters this repository; how it was made, where it is
/// kept and how to change it: `docs/releasing.md`, "Once: setting up".
/// `None` would trust no signer by default (a release refuses it).
pub const PROJECT_PUBLIC_KEY: Option<&str> = Some("RWRRrOboYaSSURQItsSyqXb7rYqYL2qq8aplkpzM65e/oyK41jwtbq/C");

/// The fingerprint of [`PROJECT_PUBLIC_KEY`] as published (the SHA-256 of
/// its 42 bytes, as [`fingerprint_text`] shows it): a test checks the two
/// agree, so neither changes alone.
pub const PROJECT_KEY_FINGERPRINT: &str =
    "72ec 3bb7 2b80 e81d 4db4 ed4e 4693 ce38 6eb3 624e 2e47 0d1f 0cc2 c988 4016 39d0";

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
    /// The signature was not made for this plugin and version (its trusted
    /// comment isn't `kontofux-plugin <id> <version>`).
    OtherPurpose,
}

impl std::fmt::Display for SignatureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SignatureError::BadKey => "the plugin's public key is not a supported minisign key",
            SignatureError::Malformed => "the plugin's signature is not a minisign signature",
            SignatureError::Invalid => "the plugin's signature doesn't match its manifest",
            SignatureError::OtherPurpose => "the plugin's signature was made for another plugin or version",
        })
    }
}

impl std::error::Error for SignatureError {}

/// The identity of the signer with the public key `key` (decoded).
pub fn signer_of(key: &[u8; PUBLIC_KEY_LEN]) -> SignerId {
    SignerId::from_bytes(Sha256::digest(key).into())
}

/// What a verified signature says: who signed, and (signed with it) what
/// for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub signer: Signer,
    /// The signature's trusted comment; `None` for an unsigned bundle.
    trusted_comment: Option<String>,
}

/// The trusted comment a plugin's signature carries: `kontofux-plugin
/// <id> <version>` (minisign's `-t`).
pub fn purpose(id: &PluginId, version: PluginVersion) -> String {
    format!("kontofux-plugin {id} {version}")
}

impl Verified {
    /// Whether the signature was made for the plugin `id` at `version`
    /// (always for an unsigned bundle, which has no signature to bind).
    pub fn signed_for(&self, id: &PluginId, version: PluginVersion) -> bool {
        match (&self.signer, &self.trusted_comment) {
            (Signer::Unsigned, None) => true,
            (Signer::Key { .. }, Some(comment)) => *comment == purpose(id, version),
            _ => false,
        }
    }
}

/// Checks the signature of `head`'s manifest with the public key it
/// carries; says who signed it and what for. An unsigned bundle is
/// [`Signer::Unsigned`] (only dev mode reads it further); a key without a
/// signature or the other way round is [`SignatureError::Malformed`].
pub fn verify(head: &BundleHead) -> Result<Verified, SignatureError> {
    let (key, signature) = match (&head.public_key, &head.signature) {
        (Some(key), Some(signature)) => (key, signature),
        (None, None) => return Ok(Verified { signer: Signer::Unsigned, trusted_comment: None }),
        _ => return Err(SignatureError::Malformed),
    };
    let public_key =
        minisign_verify::PublicKey::from_base64(&Base64::encode_string(key)).map_err(|_| SignatureError::BadKey)?;
    let signature = minisign_verify::Signature::decode(signature).map_err(|_| SignatureError::Malformed)?;
    public_key.verify(&head.manifest, &signature, false).map_err(|_| SignatureError::Invalid)?;
    let key_id = <[u8; 8]>::try_from(&key[2..10]).expect("a key holds its id");
    Ok(Verified {
        signer: Signer::Key { signer: signer_of(key), key_id },
        trusted_comment: Some(signature.trusted_comment().to_owned()),
    })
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
    /// The key built into this version ([`PROJECT_PUBLIC_KEY`]; none if it
    /// were `None`).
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
        let signer = Signer::Key { signer: key.signer(), key_id: key.key_id() };
        assert_eq!(verify(&bundle).map(|verified| verified.signer), Ok(signer));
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
        let verified = verify(&head(&own)).unwrap().signer;
        assert_ne!(verified.id(), signer.signer());
        assert_eq!(verified, Signer::Key { signer: impostor.signer(), key_id: signer.key_id() });
    }

    #[test]
    fn the_trusted_comment_is_covered_too() {
        let key = TestKey::new();
        let signature = key.sign_with(b"m", "kontofux-plugin demo 1.0.0").replace("demo 1.0.0", "demo 9.0.0");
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
        assert_eq!(verify(&bundle).map(|verified| verified.signer), Ok(Signer::Unsigned));
        assert_eq!(Signer::Unsigned.id(), UNSIGNED_SIGNER);
        assert_ne!(TestKey::new().signer(), UNSIGNED_SIGNER);
    }

    /// The reader admits no half-signed bundle; should one get this far, it
    /// is malformed, never unsigned.
    #[test]
    fn a_half_signed_head_is_malformed_not_unsigned() {
        let key = TestKey::new();
        let signature = key.sign(b"m");
        let half = [
            BundleHead::for_test(Some(key.public_key()), b"m", None),
            BundleHead::for_test(None, b"m", Some(&signature)),
        ];
        for head in half {
            assert_eq!(verify(&head), Err(SignatureError::Malformed));
        }
    }

    /// A signature names what it was made for: exactly this plugin and
    /// version, so no other file signed with the key passes for a plugin.
    #[test]
    fn a_signature_is_made_for_one_plugin_and_version() {
        let key = TestKey::new();
        let id = PluginId::new("example-card").unwrap();
        let version = PluginVersion::parse("1.2.0").unwrap();
        let signed = |comment: &str| {
            let bundle = pack(Some(&key.public_key()), b"m", Some(&key.sign_with(b"m", comment)), b"c");
            verify(&head(&bundle)).unwrap()
        };
        assert!(signed("kontofux-plugin example-card 1.2.0").signed_for(&id, version));
        for other in [
            "kontofux-plugin example-card 1.1.0",
            "kontofux-plugin other 1.2.0",
            "kontofux-plugin example-card 1.2.0 ",
            "timestamp:1556193335\tfile:manifest.toml\thashed",
            "",
        ] {
            assert!(!signed(other).signed_for(&id, version), "{other:?}");
        }
        let unsigned = verify(&head(&pack(None, b"m", None, b"c"))).unwrap();
        assert!(unsigned.signed_for(&id, version));
        assert_eq!(purpose(&id, version), "kontofux-plugin example-card 1.2.0");
    }

    /// The minisign tool's own output verifies: the vector of
    /// minisign-verify 0.3.2's tests (`verify_prehashed`, MIT), a signature
    /// of the four bytes `test` made with the minisign tool. It holds no
    /// secret key, and it is no plugin's: its trusted comment is
    /// minisign's default, so nothing signed like it passes for a plugin.
    #[test]
    fn a_signature_made_by_the_minisign_tool_verifies() {
        const PUBLIC_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        const SIGNATURE: &str = "untrusted comment: signature from minisign secret key\n\
            RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
            trusted comment: timestamp:1556193335\tfile:test\n\
            y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==\n";
        const LEGACY: &str = "untrusted comment: signature from minisign secret key\n\
            RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
            trusted comment: timestamp:1555779966\tfile:test\n\
            QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==\n";
        let key = decode_public_key(PUBLIC_KEY).unwrap();
        let bundle = |manifest: &[u8], signature: &str| head(&pack(Some(&key), manifest, Some(signature), b"c"));
        let key_id = [0x1f, 0xe8, 0xb4, 0x42, 0x18, 0x0f, 0x62, 0xe7];

        let verified = verify(&bundle(b"test", SIGNATURE)).unwrap();

        assert_eq!(verified.signer, Signer::Key { signer: signer_of(&key), key_id });
        assert_eq!(key_id_text(&key_id), "E7620F1842B4E81F", "as minisign shows it");
        let version = PluginVersion { major: 1, minor: 0, patch: 0 };
        assert!(!verified.signed_for(&PluginId::new("test").unwrap(), version));
        assert_eq!(verify(&bundle(b"Test", SIGNATURE)), Err(SignatureError::Invalid));
        assert_eq!(verify(&bundle(b"test", LEGACY)), Err(SignatureError::Invalid), "legacy signatures are refused");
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

    /// The built-in key is a valid minisign public key, the only trust
    /// root, and has the published fingerprint.
    #[test]
    fn the_built_in_project_key_is_the_published_one() {
        let line = PROJECT_PUBLIC_KEY.expect("the project's key is built in");
        let key = decode_public_key(line).expect("PROJECT_PUBLIC_KEY is a minisign public key");
        assert_eq!(TrustRoots::built_in(), TrustRoots::of(vec![signer_of(&key)]));
        assert_eq!(fingerprint_text(&signer_of(&key)), PROJECT_KEY_FINGERPRINT);
        assert_eq!(key_id_text(key[2..10].try_into().unwrap()), "5192A461E8E6AC51");
    }

    /// Without a project key nobody is trusted by default: every key-signed
    /// bundle needs a developer the user trusts.
    #[test]
    fn without_a_project_key_no_signer_is_trusted_by_default() {
        let (key, developer) = (TestKey::new(), TestKey::new());
        let mut database = Database::empty();
        database.trust_signer(TrustedKey { signer: developer.signer(), name: "Erika".into() });
        let signer = |key: &TestKey| Signer::Key { signer: key.signer(), key_id: key.key_id() };
        let roots = TrustRoots::default();
        assert_eq!(roots.trust(&signer(&key), database.plugins()), Trust::Untrusted);
        assert_eq!(roots.trust(&signer(&developer), database.plugins()), Trust::Developer("Erika".into()));
        assert_eq!(roots.trust(&Signer::Unsigned, database.plugins()), Trust::Unsigned);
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
