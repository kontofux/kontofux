/* seal.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! For the tests only: seals made-up payloads to a made-up key the way
//! open-banking.io seals the user's data (ECDH P-256 with an ephemeral key,
//! HKDF-SHA256, AES-256-GCM; wire `0x01 | ephemeral point (65) | nonce (12)
//! | tag (16) | ciphertext`), as the service's own fixture generator does
//! (`tools/generate-fixtures.mjs` in github.com/open-banking-io/clients,
//! MIT). The plugin itself only decrypts, with upstream's unchanged code;
//! `tests/upstream.rs` checks that code against upstream's own vectors, and
//! that what this seals opens with it.
//!
//! Deterministic: the "ephemeral" key and the nonce come from a counter, so
//! the tests' answers are the same on every run. Never use this for real
//! data.

use std::cell::Cell;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hkdf::Hkdf;
use p256::pkcs8::EncodePrivateKey;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

const INFO: &[u8] = b"bank.core.ci/zk/v1";

thread_local! {
    static SEALED: Cell<u64> = const { Cell::new(0) };
}

/// A made-up P-256 key derived from `label`.
pub fn key(label: &str) -> SecretKey {
    let mut counter = 0u8;
    loop {
        let bytes = Sha256::digest([label.as_bytes(), &[counter]].concat());
        if let Ok(key) = SecretKey::from_slice(&bytes) {
            return key;
        }
        counter += 1;
    }
}

/// `key` as a credentials bundle holds it: base64 PKCS#8.
pub fn pkcs8_base64(key: &SecretKey) -> String {
    BASE64.encode(key.to_pkcs8_der().unwrap().as_bytes())
}

/// `payload` sealed to `recipient`, base64.
pub fn seal(recipient: &PublicKey, payload: &[u8]) -> String {
    let n = SEALED.with(|sealed| {
        let n = sealed.get();
        sealed.set(n + 1);
        n
    });
    let ephemeral = key(&format!("ephemeral {n}"));
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), recipient.as_affine());
    let mut aes_key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&[0u8; 32]), shared.raw_secret_bytes()).expand(INFO, &mut aes_key).unwrap();
    let nonce: [u8; 12] = Sha256::digest(format!("nonce {n}").as_bytes())[..12].try_into().unwrap();
    let sealed = Aes256Gcm::new_from_slice(&aes_key).unwrap().encrypt(&Nonce::from(nonce), payload).unwrap();
    let (ciphertext, tag) = sealed.split_at(sealed.len() - 16);
    let mut envelope = vec![1u8];
    envelope.extend_from_slice(&ephemeral.public_key().to_sec1_bytes());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(tag);
    envelope.extend_from_slice(ciphertext);
    BASE64.encode(envelope)
}
