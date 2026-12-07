/* demo.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Dev mode's bank: the local `kontofux-demobank` (docs/architecture.md,
//! "Dev mode: the demo bank").
//!
//! In dev mode the helper talks to no bank but the demo bank on this
//! machine: over TLS like a real one, trusting only the demo bank's own
//! certificate authority ([`DemoBank`], pinned), and only to a loopback host
//! ([`admits_server`]). Its bank directory ([`lookup`]) knows the demo
//! bank's two banks, and logins without a product registration use
//! [`DEMO_PRODUCT_ID`] (the demo bank admits any product).

use kontofux_fints_http::HttpsTransport;

/// The largest certificate file accepted: a certificate authority's DER
/// encoding is one or two KiB.
pub const MAX_CA_LEN: usize = 64 * 1024;

/// The product registration demo logins send when none is set. Never sent
/// outside dev mode: real banks only admit registered products.
pub const DEMO_PRODUCT_ID: &str = "KONTOFUXDEMO";

/// The demo bank's certificate authority, the only one trusted in dev mode.
#[derive(Clone)]
pub struct DemoBank {
    ca: Vec<u8>,
}

/// Why a certificate authority can't be the demo bank's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoBankError {
    /// Empty, or larger than [`MAX_CA_LEN`].
    BadSize,
    /// Not a DER-encoded X.509 certificate.
    NotACertificate,
}

impl std::fmt::Display for DemoBankError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadSize => write!(f, "the demo bank's certificate is empty or larger than {MAX_CA_LEN} bytes"),
            Self::NotACertificate => f.write_str("the demo bank's certificate is not a DER-encoded certificate"),
        }
    }
}

impl std::error::Error for DemoBankError {}

impl DemoBank {
    /// The demo bank whose certificate authority is `ca_der` (the contents
    /// of the demo bank's `var/tls/ca.der`). Checked now, so a wrong file
    /// fails when the helper starts, not at the first bank contact.
    pub fn new(ca_der: Vec<u8>) -> Result<Self, DemoBankError> {
        if ca_der.is_empty() || ca_der.len() > MAX_CA_LEN {
            return Err(DemoBankError::BadSize);
        }
        // Building a transport parses the certificate; nothing is sent.
        HttpsTransport::builder("https://127.0.0.1/")
            .root_certificate(ca_der.clone())
            .without_platform_roots()
            .build()
            .map_err(|_| DemoBankError::NotACertificate)?;
        Ok(Self { ca: ca_der })
    }

    /// The certificate authority, DER-encoded.
    pub fn ca(&self) -> &[u8] {
        &self.ca
    }
}

impl std::fmt::Debug for DemoBank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DemoBank").field("ca_len", &self.ca.len()).finish()
    }
}

/// Whether dev mode may connect to `server_url`: only a loopback host.
pub fn admits_server(server_url: &str) -> bool {
    kontofux_model::fints::is_loopback_server(server_url)
}

/// A bank of the demo bank's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoDirectoryEntry {
    pub name: String,
    pub server_url: String,
}

/// The demo bank's banks, by bank code: the bank's name and server.
const DIRECTORY: &[(&str, &str, &str)] = &[
    ("99912345", "Kontofux Demobank", "https://127.0.0.1:3443/fints/demo"),
    ("99987654", "Kontofux Demobank (Legacy)", "https://127.0.0.1:3443/fints/legacy"),
];

/// The demo bank with `bank_code`, if it is one.
pub fn lookup(bank_code: &str) -> Option<DemoDirectoryEntry> {
    DIRECTORY
        .iter()
        .find(|(code, _, _)| *code == bank_code)
        .map(|(_, name, url)| DemoDirectoryEntry { name: (*name).to_owned(), server_url: (*url).to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_servers_are_admitted() {
        assert!(admits_server("https://127.0.0.1:3443/fints/demo"));
        assert!(admits_server("https://localhost:3443/fints/demo"));
        assert!(admits_server("https://[::1]:3443/fints/demo"));
        assert!(!admits_server("https://fints.example.com/"));
        assert!(!admits_server("https://127.0.0.1.example.com/"));
        assert!(!admits_server("http://127.0.0.1:3443/"));
    }

    #[test]
    fn the_directory_knows_the_demo_banks_and_only_them() {
        let demo = lookup("99912345").unwrap();
        assert_eq!(demo.server_url, "https://127.0.0.1:3443/fints/demo");
        assert!(lookup("99987654").unwrap().server_url.ends_with("/legacy"));
        assert_eq!(lookup("12030000"), None);
        for (code, _, url) in DIRECTORY {
            assert!(admits_server(url), "{code}");
        }
    }

    #[test]
    fn a_certificate_authority_is_pinned() {
        let ca = include_bytes!("../tests/fixtures/test-ca.der").to_vec();
        assert_eq!(DemoBank::new(ca.clone()).unwrap().ca(), ca.as_slice());
    }

    #[test]
    fn a_certificate_authority_must_be_a_certificate_of_sensible_size() {
        assert_eq!(DemoBank::new(Vec::new()).unwrap_err(), DemoBankError::BadSize);
        assert_eq!(DemoBank::new(vec![0x30; MAX_CA_LEN + 1]).unwrap_err(), DemoBankError::BadSize);
        assert_eq!(DemoBank::new(b"-----BEGIN CERTIFICATE-----".to_vec()).unwrap_err(), DemoBankError::NotACertificate);
    }
}
