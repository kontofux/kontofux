/* test_bundles.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Signed plugin bundles for the tests, made the way the `minisign` tool
//! makes its signatures (BLAKE2b-512 of the file, then Ed25519, and a
//! global signature over the signature and its trusted comment). Every
//! [`TestKey`] is made in memory from the system's random generator when a
//! test runs: no signing key is stored or committed anywhere.

use base64ct::{Base64, Encoding};
use blake2::{Blake2b512, Digest};
use ed25519_compact::{KeyPair, Seed};
use kontofux_core::plugin::SignerId;

use super::bundle::{pack, PUBLIC_KEY_LEN};
use super::signature::signer_of;

/// A throwaway minisign key.
pub(crate) struct TestKey {
    pair: KeyPair,
    key_id: [u8; 8],
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system's random generator");
    bytes
}

impl TestKey {
    pub(crate) fn new() -> Self {
        Self::with_key_id(random())
    }

    /// A new key that names `key_id` (as anyone may).
    pub(crate) fn with_key_id(key_id: [u8; 8]) -> Self {
        Self { pair: KeyPair::from_seed(Seed::new(random())), key_id }
    }

    /// The public key as a bundle carries it.
    pub(crate) fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        let mut key = [0u8; PUBLIC_KEY_LEN];
        key[..2].copy_from_slice(b"Ed");
        key[2..10].copy_from_slice(&self.key_id);
        key[10..].copy_from_slice(&self.pair.pk[..]);
        key
    }

    pub(crate) fn key_id(&self) -> [u8; 8] {
        self.key_id
    }

    pub(crate) fn signer(&self) -> SignerId {
        signer_of(&self.public_key())
    }

    fn signature_file(&self, algorithm: &[u8; 2], signed: &[u8], trusted: &str) -> String {
        let signature = self.pair.sk.sign(signed, None);
        let global = self.pair.sk.sign([&signature[..], trusted.as_bytes()].concat(), None);
        let mut line = algorithm.to_vec();
        line.extend_from_slice(&self.key_id);
        line.extend_from_slice(&signature[..]);
        format!(
            "untrusted comment: signature from a test key\n{}\ntrusted comment: {trusted}\n{}\n",
            Base64::encode_string(&line),
            Base64::encode_string(&global[..])
        )
    }

    /// minisign's signature file of `manifest` (pre-hashed, its default)
    /// with the trusted comment `trusted`.
    pub(crate) fn sign_with(&self, manifest: &[u8], trusted: &str) -> String {
        self.signature_file(b"ED", &Blake2b512::digest(manifest), trusted)
    }

    /// The signature file of `manifest` as a plugin's is made: its trusted
    /// comment names the `id` and `version` of the manifest's text (`test`
    /// if it has none).
    pub(crate) fn sign(&self, manifest: &[u8]) -> String {
        let text = String::from_utf8_lossy(manifest);
        let field = |name: &str| {
            let prefix = format!("{name} = \"");
            text.lines().find_map(|line| line.strip_prefix(&prefix)?.strip_suffix('"').map(str::to_owned))
        };
        let trusted = match (field("id"), field("version")) {
            (Some(id), Some(version)) => format!("kontofux-plugin {id} {version}"),
            _ => "test".to_owned(),
        };
        self.sign_with(manifest, &trusted)
    }

    /// A legacy signature (not pre-hashed), which Kontofux refuses.
    pub(crate) fn sign_legacy(&self, manifest: &[u8]) -> String {
        self.signature_file(b"Ed", manifest, "test")
    }

    /// A bundle of `manifest` signed by this key, with `code`.
    pub(crate) fn bundle(&self, manifest: &[u8], code: &[u8]) -> Vec<u8> {
        pack(Some(&self.public_key()), manifest, Some(&self.sign(manifest)), code)
    }
}

/// A fresh, self-removing directory below the system's temporary one.
pub(crate) struct TempDir(std::path::PathBuf);

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        let suffix: [u8; 8] = random();
        let dir = std::env::temp_dir().join(format!("kontofux-app-test-{label}-{:016x}", u64::from_le_bytes(suffix)));
        std::fs::create_dir(&dir).expect("a new test directory");
        TempDir(dir)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }

    pub(crate) fn join(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
