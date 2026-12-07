/* fints.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Checks for the user-entered settings of a FinTS PIN/TAN login
//! ([`crate::FinTsPinTan`]) and the FinTS product registration.
//!
//! These are FinTS rules, the same for every FinTS implementation: the UI
//! uses them to validate input as it is typed, and the banking backend
//! checks the same values again before using them.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Longest server URL accepted.
pub const MAX_SERVER_URL_LEN: usize = 512;
/// Longest user id or customer id accepted. FinTS allows 30 characters;
/// a little slack costs nothing and avoids rejecting odd bank setups.
pub const MAX_LOGIN_ID_LEN: usize = 64;
/// Longest TAN medium name accepted (FinTS allows 32 characters).
pub const MAX_TAN_MEDIUM_LEN: usize = 64;

/// Why an entered value can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinTsInputError {
    /// Nothing entered where something is required.
    Empty,
    /// A German bank code ("Bankleitzahl") has exactly 8 digits.
    BankCodeNotEightDigits,
    /// Only `https://` URLs are accepted: FinTS PIN/TAN always runs over
    /// TLS, and a plain-text connection would expose the PIN.
    NotHttps,
    /// Not a usable URL (no host, spaces, control characters, ...).
    MalformedUrl,
    TooLong,
    /// Contains control characters.
    InvalidCharacters,
}

impl fmt::Display for FinTsInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FinTsInputError::Empty => "nothing entered",
            FinTsInputError::BankCodeNotEightDigits => "a bank code has exactly 8 digits",
            FinTsInputError::NotHttps => "only https:// server addresses are allowed",
            FinTsInputError::MalformedUrl => "not a valid server address",
            FinTsInputError::TooLong => "too long",
            FinTsInputError::InvalidCharacters => "contains control characters",
        })
    }
}

impl std::error::Error for FinTsInputError {}

/// A German bank code as entered (spaces allowed, e.g. "120 300 00"),
/// normalized to its 8 digits.
pub fn normalize_bank_code(input: &str) -> Result<String, FinTsInputError> {
    let digits: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.is_empty() {
        return Err(FinTsInputError::Empty);
    }
    if digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit()) {
        Ok(digits)
    } else {
        Err(FinTsInputError::BankCodeNotEightDigits)
    }
}

/// The default port of `https://`.
pub const HTTPS_PORT: u16 = 443;

/// A FinTS server URL as entered, trimmed. Must be an absolute `https://`
/// URL with a host; anything else is refused (fail closed).
pub fn normalize_server_url(input: &str) -> Result<String, FinTsInputError> {
    split_server_url(input).map(|parts| format!("https://{}", parts.rest))
}

/// The TCP port a FinTS server URL connects to: the one it names, or 443.
/// `None` for anything [`normalize_server_url`] refuses.
pub fn server_port(url: &str) -> Option<u16> {
    split_server_url(url).ok().map(|parts| parts.port.unwrap_or(HTTPS_PORT))
}

/// Whether a FinTS server URL names this machine by a loopback host:
/// `127.0.0.1`, `[::1]` or `localhost`, exactly. Dev mode talks only to such
/// servers (the local demo bank); anything else, including a URL
/// [`normalize_server_url`] refuses, is not one (fail closed).
pub fn is_loopback_server(url: &str) -> bool {
    split_server_url(url)
        .is_ok_and(|parts| matches!(parts.host, "127.0.0.1" | "::1") || parts.host.eq_ignore_ascii_case("localhost"))
}

/// A checked server URL, split.
struct ServerUrl<'a> {
    /// What follows `https://`.
    rest: &'a str,
    /// The host, without the brackets of an IPv6 literal.
    host: &'a str,
    /// The explicit port, if any.
    port: Option<u16>,
}

/// Checks a server URL (see [`normalize_server_url`]) and splits it.
fn split_server_url(input: &str) -> Result<ServerUrl<'_>, FinTsInputError> {
    let url = input.trim();
    if url.is_empty() {
        return Err(FinTsInputError::Empty);
    }
    if url.len() > MAX_SERVER_URL_LEN {
        return Err(FinTsInputError::TooLong);
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(FinTsInputError::MalformedUrl);
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(FinTsInputError::NotHttps);
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(FinTsInputError::NotHttps);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // No credentials in the URL, and a host must be present.
    if authority.contains('@') {
        return Err(FinTsInputError::MalformedUrl);
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        // An IPv6 literal.
        let (address, after) = bracketed.split_once(']').ok_or(FinTsInputError::MalformedUrl)?;
        let ipv6 = !address.is_empty() && address.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
        if !ipv6 {
            return Err(FinTsInputError::MalformedUrl);
        }
        (address, after.strip_prefix(':').map(Some).unwrap_or((!after.is_empty()).then_some("")))
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
        let hostname = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        if !hostname {
            return Err(FinTsInputError::MalformedUrl);
        }
        (host, port)
    };
    debug_assert!(!host.is_empty());
    let port = match port {
        Some(port) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            Some(port.parse::<u16>().map_err(|_| FinTsInputError::MalformedUrl)?)
        }
        Some(_) => return Err(FinTsInputError::MalformedUrl),
        None => None,
    };
    Ok(ServerUrl { rest, host, port })
}

/// A user id ("Anmeldename"/"Benutzerkennung") or customer id, trimmed.
pub fn normalize_login_id(input: &str) -> Result<String, FinTsInputError> {
    bounded_text(input, MAX_LOGIN_ID_LEN)
}

/// An optional customer id: empty input means "none" (the bank uses the
/// user id).
pub fn normalize_optional_login_id(input: &str) -> Result<Option<String>, FinTsInputError> {
    optional(normalize_login_id(input))
}

/// An optional TAN medium name (e.g. the name of a TAN generator or phone
/// as registered with the bank).
pub fn normalize_tan_medium(input: &str) -> Result<Option<String>, FinTsInputError> {
    optional(bounded_text(input, MAX_TAN_MEDIUM_LEN))
}

fn optional(result: Result<String, FinTsInputError>) -> Result<Option<String>, FinTsInputError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(FinTsInputError::Empty) => Ok(None),
        Err(e) => Err(e),
    }
}

fn bounded_text(input: &str, max_chars: usize) -> Result<String, FinTsInputError> {
    let value = input.trim();
    if value.is_empty() {
        return Err(FinTsInputError::Empty);
    }
    if value.chars().count() > max_chars {
        return Err(FinTsInputError::TooLong);
    }
    if value.chars().any(char::is_control) {
        return Err(FinTsInputError::InvalidCharacters);
    }
    Ok(value.to_owned())
}

/// The longest application version FinTS transmits.
pub const MAX_PRODUCT_VERSION_LEN: usize = 5;

/// The application version as FinTS transmits it (at most
/// [`MAX_PRODUCT_VERSION_LEN`] characters): `version` itself if it fits,
/// else its first two components ("12.3"), else `None` (the backend then
/// sends its own).
pub fn product_version(version: &str) -> Option<String> {
    let fits = |v: &str| !v.is_empty() && v.len() <= MAX_PRODUCT_VERSION_LEN && v.bytes().all(|b| b.is_ascii_graphic());
    if fits(version) {
        return Some(version.to_owned());
    }
    let short: Vec<&str> = version.splitn(3, '.').take(2).collect();
    let short = short.join(".");
    fits(&short).then_some(short)
}

/// A FinTS product registration id: the id the German banking industry
/// (Deutsche Kreditwirtschaft) assigns to a registered FinTS application,
/// sent with every connection. Up to [`FinTsProductId::MAX_LEN`] ASCII
/// letters and digits.
///
/// Stored inline so `kontofux_core::Settings` stays `Copy`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FinTsProductId {
    bytes: [u8; Self::MAX_LEN],
    len: u8,
}

impl FinTsProductId {
    pub const MAX_LEN: usize = 25;

    /// Validates `id` (trimmed). Empty input is an error; see
    /// [`FinTsProductId::parse_optional`] for an optional setting.
    pub fn new(id: &str) -> Result<Self, FinTsInputError> {
        let id = id.trim();
        if id.is_empty() {
            return Err(FinTsInputError::Empty);
        }
        if id.len() > Self::MAX_LEN {
            return Err(FinTsInputError::TooLong);
        }
        if !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(FinTsInputError::InvalidCharacters);
        }
        let mut bytes = [0; Self::MAX_LEN];
        bytes[..id.len()].copy_from_slice(id.as_bytes());
        Ok(Self { bytes, len: id.len() as u8 })
    }

    /// `None` for empty input (use the backend's default).
    pub fn parse_optional(id: &str) -> Result<Option<Self>, FinTsInputError> {
        match Self::new(id) {
            Ok(id) => Ok(Some(id)),
            Err(FinTsInputError::Empty) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn as_str(&self) -> &str {
        // Only ASCII alphanumerics are ever stored.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl fmt::Debug for FinTsProductId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FinTsProductId").field(&self.as_str()).finish()
    }
}

impl fmt::Display for FinTsProductId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for FinTsProductId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FinTsProductId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        Self::new(&id).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bank_codes_have_eight_digits_and_may_be_spaced() {
        assert_eq!(normalize_bank_code("12030000").unwrap(), "12030000");
        assert_eq!(normalize_bank_code(" 120 300 00 ").unwrap(), "12030000");
        assert_eq!(normalize_bank_code(""), Err(FinTsInputError::Empty));
        assert_eq!(normalize_bank_code("1203000"), Err(FinTsInputError::BankCodeNotEightDigits));
        assert_eq!(normalize_bank_code("120300001"), Err(FinTsInputError::BankCodeNotEightDigits));
        assert_eq!(normalize_bank_code("1203000a"), Err(FinTsInputError::BankCodeNotEightDigits));
        // Non-ASCII digits are not bank code digits.
        assert_eq!(normalize_bank_code("١٢٣٤٥٦٧٨"), Err(FinTsInputError::BankCodeNotEightDigits));
    }

    #[test]
    fn server_urls_must_be_https_with_a_host() {
        assert_eq!(
            normalize_server_url(" https://fints.example.com/fints ").unwrap(),
            "https://fints.example.com/fints"
        );
        assert_eq!(normalize_server_url("HTTPS://fints.example.com").unwrap(), "https://fints.example.com");
        assert_eq!(normalize_server_url("https://fints.example.com:443/x").unwrap(), "https://fints.example.com:443/x");
        assert_eq!(normalize_server_url("https://[2001:db8::1]:8443/").unwrap(), "https://[2001:db8::1]:8443/");
        assert_eq!(normalize_server_url(""), Err(FinTsInputError::Empty));
        assert_eq!(normalize_server_url("http://fints.example.com"), Err(FinTsInputError::NotHttps));
        assert_eq!(normalize_server_url("fints.example.com"), Err(FinTsInputError::NotHttps));
        assert_eq!(normalize_server_url("ftp://fints.example.com"), Err(FinTsInputError::NotHttps));
        assert_eq!(normalize_server_url("https://"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https:///path"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https://user:pw@host/"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https://ho st/"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https://host:99999/"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https://host:/"), Err(FinTsInputError::MalformedUrl));
        assert_eq!(normalize_server_url("https://host/\u{7}"), Err(FinTsInputError::MalformedUrl));
        let long = format!("https://example.com/{}", "a".repeat(MAX_SERVER_URL_LEN));
        assert_eq!(normalize_server_url(&long), Err(FinTsInputError::TooLong));
    }

    #[test]
    fn the_server_port_is_explicit_or_https() {
        assert_eq!(server_port("https://fints.example.com/fints"), Some(443));
        assert_eq!(server_port("https://fints.example.com:8443/fints"), Some(8443));
        assert_eq!(server_port("https://[2001:db8::1]:3000/"), Some(3000));
        assert_eq!(server_port("https://[2001:db8::1]/"), Some(443));
        assert_eq!(server_port("https://host:0/"), Some(0));
        assert_eq!(server_port("http://fints.example.com:80/"), None);
        assert_eq!(server_port("https://host:99999/"), None);
    }

    #[test]
    fn only_loopback_hosts_are_loopback_servers() {
        for url in [
            "https://127.0.0.1:3443/fints/demo",
            "https://[::1]:3443/x",
            "https://LocalHost:3443/",
            "https://localhost/",
        ] {
            assert!(is_loopback_server(url), "{url}");
        }
        for url in [
            "https://127.0.0.2:3443/",
            "https://127.000.000.001/",
            "https://localhost.example.com/",
            "https://example.com/127.0.0.1",
            "https://[::2]/",
            "http://127.0.0.1:3443/",
            "https://127.0.0.1:99999/",
            "",
        ] {
            assert!(!is_loopback_server(url), "{url}");
        }
    }

    #[test]
    fn login_ids_are_trimmed_and_bounded() {
        assert_eq!(normalize_login_id("  max.mustermann ").unwrap(), "max.mustermann");
        assert_eq!(normalize_login_id(" "), Err(FinTsInputError::Empty));
        assert_eq!(normalize_login_id(&"x".repeat(MAX_LOGIN_ID_LEN + 1)), Err(FinTsInputError::TooLong));
        assert_eq!(normalize_login_id("a\u{0}b"), Err(FinTsInputError::InvalidCharacters));
        assert_eq!(normalize_optional_login_id("").unwrap(), None);
        assert_eq!(normalize_optional_login_id("4711").unwrap().as_deref(), Some("4711"));
        assert_eq!(normalize_tan_medium("  ").unwrap(), None);
        assert_eq!(normalize_tan_medium("My Phone").unwrap().as_deref(), Some("My Phone"));
    }

    #[test]
    fn product_versions_fit_fints() {
        assert_eq!(product_version("0.1.0").as_deref(), Some("0.1.0"));
        assert_eq!(product_version("12.3.4").as_deref(), Some("12.3"));
        assert_eq!(product_version("123456.1"), None);
        assert_eq!(product_version(""), None);
        assert_eq!(product_version("1 2"), None);
    }

    #[test]
    fn product_ids_are_short_and_alphanumeric() {
        let id = FinTsProductId::new(" ABC123 ").unwrap();
        assert_eq!(id.as_str(), "ABC123");
        assert_eq!(FinTsProductId::new(&"A".repeat(25)).unwrap().as_str().len(), 25);
        assert_eq!(FinTsProductId::new(&"A".repeat(26)), Err(FinTsInputError::TooLong));
        assert_eq!(FinTsProductId::new("AB-1"), Err(FinTsInputError::InvalidCharacters));
        assert_eq!(FinTsProductId::parse_optional("").unwrap(), None);
        assert!(FinTsProductId::parse_optional("Ä").is_err());
    }
}
