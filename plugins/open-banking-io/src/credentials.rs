/* credentials.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The connection's secret: the user's `credentials.json` from
//! open-banking.io (its API key and the private key their data is
//! encrypted to), as the credential-bundle prompt answers it.
//!
//! Both secrets are held in buffers wiped on drop ([`Zeroizing`], and
//! p256's own [`SecretKey`]), are never shown by `Debug`, and never go into
//! an error, a log line or the state. The API key goes only into the
//! `X-Api-Key` header of requests to `https://open-banking.io`; the private key
//! never leaves the plugin.
//!
//! The bundle's `apiBaseUrl` is not followed: the plugin reaches only the
//! documented API (its manifest's one host). A bundle for another server
//! (a staging or self-hosted one) is refused rather than sent elsewhere.

use std::fmt;

use p256::SecretKey;
use zeroize::Zeroizing;

use crate::api::BASE;
use crate::models::CredentialsBundle;

/// The longest API key taken (they are far shorter): it travels in a
/// header.
const MAX_API_KEY_LEN: usize = 512;

/// What the plugin needs of the bundle.
pub struct Credentials {
    api_key: Zeroizing<String>,
    private_key: SecretKey,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials([redacted])")
    }
}

/// Why a bundle can't be used. Says nothing of its contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialsError {
    /// Not a credentials bundle (not JSON, or not an object).
    NotABundle,
    /// It has no usable API key.
    NoApiKey,
    /// Its private key is missing or not a P-256 PKCS#8 key.
    BadPrivateKey,
    /// It is for another server than the documented API.
    OtherServer,
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CredentialsError::NotABundle => "the credentials are not an open-banking.io credentials.json",
            CredentialsError::NoApiKey => "the credentials have no usable API key",
            CredentialsError::BadPrivateKey => "the credentials have no usable private key",
            CredentialsError::OtherServer => "the credentials are for another server than https://open-banking.io",
        })
    }
}

impl Credentials {
    /// The bundle `text` (the JSON of `credentials.json`).
    pub fn parse(text: &str) -> Result<Self, CredentialsError> {
        let mut bundle: CredentialsBundle =
            serde_json::from_str(text.trim()).map_err(|_| CredentialsError::NotABundle)?;
        // Out of the bundle at once, into buffers wiped on drop.
        let api_key = Zeroizing::new(bundle.api_key.take().unwrap_or_default());
        let private_key = Zeroizing::new(std::mem::take(&mut bundle.encryption_key.private_key));
        if !is_our_server(&bundle.api_base_url) {
            return Err(CredentialsError::OtherServer);
        }
        let api_key_text = api_key.trim();
        let usable = !api_key_text.is_empty()
            && api_key_text.len() <= MAX_API_KEY_LEN
            && api_key_text.bytes().all(|b| b.is_ascii_graphic());
        if !usable {
            return Err(CredentialsError::NoApiKey);
        }
        if private_key.trim().is_empty() {
            return Err(CredentialsError::BadPrivateKey);
        }
        let private_key =
            crate::envelope::load_private_key(&private_key).map_err(|_| CredentialsError::BadPrivateKey)?;
        Ok(Credentials { api_key: Zeroizing::new(api_key_text.to_owned()), private_key })
    }

    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn private_key(&self) -> &SecretKey {
        &self.private_key
    }
}

/// Whether a bundle's `apiBaseUrl` names the documented API: empty (older
/// bundles), or [`BASE`] (any case, with or without a trailing slash).
fn is_our_server(address: &str) -> bool {
    let address = address.trim().trim_end_matches('/');
    address.is_empty() || address.eq_ignore_ascii_case(BASE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_documented_server_is_ours() {
        for ours in ["", "https://open-banking.io", "https://open-banking.io/", " HTTPS://Open-Banking.io "] {
            assert!(is_our_server(ours), "{ours}");
        }
        for other in [
            "https://api.staging.open-banking.io",
            "http://open-banking.io",
            "https://open-banking.io.example.com",
            "https://open-banking.io/api",
            "http://localhost:8081",
        ] {
            assert!(!is_our_server(other), "{other}");
        }
    }
}
