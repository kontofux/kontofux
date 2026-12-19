/* plugin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What identifies a plugin and a connection served by one: the plugin's
//! id, the key that signed it, its version and kind, and the settings of a
//! login through it. Persisted in the database (a plugin connection's
//! [`ConnectionKind::Plugin`](crate::ConnectionKind::Plugin), the approvals
//! of `kontofux_core`'s plugin registry) and sent between the app and the
//! process that runs plugins.
//!
//! A plugin is identified by its id **and** its signer: the database
//! approves at most one signer per id, so a plugin of the same id signed by
//! someone else never reaches the logins of the approved one.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::text::is_invisible_format;
use crate::BackendId;

/// A plugin's id as its manifest names it: 1 to [`Self::MAX_LEN`] ASCII
/// lowercase letters, digits and `-`, starting with a letter
/// (`[a-z][a-z0-9-]{0,23}`).
///
/// Persisted: the id of an approved plugin, and of the plugin a connection
/// uses. Its connections' backend is [`Self::backend_id`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PluginId(String);

impl PluginId {
    pub const MAX_LEN: usize = 24;

    /// What [`Self::backend_id`] puts before the id.
    const BACKEND_PREFIX: &'static str = "plugin-";

    /// Validates `id` (see the type documentation for the rules).
    pub fn new(id: &str) -> Result<Self, PluginIdError> {
        let bytes = id.as_bytes();
        let valid = bytes.len() <= Self::MAX_LEN
            && bytes.first().is_some_and(u8::is_ascii_lowercase)
            && bytes.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(PluginId(id.to_string()))
        } else {
            Err(PluginIdError)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The backend of the plugin's connections and of their
    /// [`BackendState`](crate::BackendState)s: `plugin-<id>`.
    pub fn backend_id(&self) -> BackendId {
        // At most 7 + 24 of BackendId's characters, starting with a letter.
        BackendId::new(&format!("{}{}", Self::BACKEND_PREFIX, self.0)).expect("a plugin id makes a valid backend id")
    }
}

impl fmt::Display for PluginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for PluginId {
    type Error = PluginIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        PluginId::new(&id)
    }
}

impl From<PluginId> for String {
    fn from(id: PluginId) -> Self {
        id.0
    }
}

/// A string that is not a valid [`PluginId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginIdError;

impl fmt::Display for PluginIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a plugin id must be 1 to {} ASCII lowercase letters, digits or '-', starting with a letter",
            PluginId::MAX_LEN
        )
    }
}

impl std::error::Error for PluginIdError {}

/// Who signed a plugin: the SHA-256 of the signer's public key, as the
/// plugin's bundle carries it.
///
/// The key id a signing tool shows is chosen by whoever makes the key, so
/// anyone can copy it: only this hash identifies a signer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SignerId([u8; 32]);

impl SignerId {
    pub const fn from_bytes(hash: [u8; 32]) -> Self {
        SignerId(hash)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SignerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignerId(")?;
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))?;
        f.write_str(")")
    }
}

/// A plugin's version, `major.minor.patch` as its manifest names it.
/// Ordered as numbers: `1.10.0` is newer than `1.9.3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PluginVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl PluginVersion {
    /// The version `text` names: exactly `major.minor.patch`, each a
    /// decimal number without a leading zero (or `0`) that fits in a
    /// `u32`. Nothing else: no `v`, pre-release or build part, so two
    /// texts never name the same version.
    pub fn parse(text: &str) -> Result<Self, PluginVersionError> {
        let mut parts = text.split('.').map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            let canonical = part.len() == 1 || !part.starts_with('0');
            if digits && canonical {
                part.parse::<u32>().map_err(|_| PluginVersionError)
            } else {
                Err(PluginVersionError)
            }
        });
        let (Some(major), Some(minor), Some(patch), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(PluginVersionError);
        };
        Ok(PluginVersion { major: major?, minor: minor?, patch: patch? })
    }
}

impl fmt::Display for PluginVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A text that is not a plugin version ([`PluginVersion::parse`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginVersionError;

impl fmt::Display for PluginVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a plugin version must be major.minor.patch, three decimal numbers")
    }
}

impl std::error::Error for PluginVersionError {}

/// What a plugin login's reference starts with ([`is_plugin_login_ref`]).
pub const PLUGIN_LOGIN_REF_PREFIX: &str = "p1.";

/// How many random bytes a plugin login's reference holds.
pub const PLUGIN_LOGIN_REF_RANDOM_BYTES: usize = 16;

/// Whether `text` has the form of a plugin login's reference (the
/// connection's `backend_ref`): [`PLUGIN_LOGIN_REF_PREFIX`], then
/// [`PLUGIN_LOGIN_REF_RANDOM_BYTES`] random bytes in unpadded URL-safe
/// base64 (22 characters).
///
/// The app chooses the reference of every new plugin login, never the
/// plugin: so a plugin can't name another connection's login and reach its
/// stored state. The app checks that the answer names exactly the
/// reference it chose; this checks only the form.
pub fn is_plugin_login_ref(text: &str) -> bool {
    /// Characters of base64 that carry 16 bytes, unpadded.
    const ENCODED_LEN: usize = (PLUGIN_LOGIN_REF_RANDOM_BYTES * 8).div_ceil(6);
    text.strip_prefix(PLUGIN_LOGIN_REF_PREFIX).is_some_and(|random| {
        random.len() == ENCODED_LEN && random.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// What a plugin is. New kinds are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginKind {
    /// Reads the website of a bank or card issuer; the user signs in through
    /// Kontofux's sign-in window.
    Website,
    /// Uses an account-information service (open banking) with the user's
    /// own access to it.
    Aggregator,
}

/// The secret a plugin's connections keep, as its manifest declares it.
/// New kinds are added at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginCredentials {
    /// None.
    None,
    /// A password (at most the PIN limit). A website plugin never receives
    /// it: only Kontofux's sign-in window fills it into the site's form.
    Password,
    /// A bundle of credentials for an account-information service (an API
    /// key and private key, at most 8 KiB), sent only as the answer to its
    /// connection's own credential prompt.
    CredentialBundle,
}

/// A login through a plugin: which plugin, signed by whom, and the login's
/// settings (e.g. the user name). The connection's backend is
/// [`PluginId::backend_id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLogin {
    pub plugin: PluginId,
    /// The signer of the plugin the login was set up with: it is only ever
    /// served by a plugin of exactly this signer.
    pub signer: SignerId,
    pub settings: PluginSettings,
}

/// The settings of a plugin login: at most [`Self::MAX_COUNT`] named
/// values, never secrets (those are remembered apart, only if the user
/// wants). Keys are 1 to [`Self::MAX_KEY_LEN`] ASCII lowercase letters,
/// digits, `-` and `_`, starting with a letter; values at most
/// [`Self::MAX_VALUE_LEN`] bytes without control characters or invisible
/// formatting (bidirectional controls, zero-width characters). Kept sorted by
/// key, each key once; checked when decoded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<PluginSetting>", into = "Vec<PluginSetting>")]
pub struct PluginSettings(Vec<PluginSetting>);

/// One value of [`PluginSettings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSetting {
    pub key: String,
    pub value: String,
}

impl PluginSettings {
    pub const MAX_COUNT: usize = 16;
    pub const MAX_KEY_LEN: usize = 32;
    pub const MAX_VALUE_LEN: usize = 256;

    /// The settings `settings`, sorted by key; refused if one breaks the
    /// rules of the type or a key comes twice.
    pub fn new(settings: impl IntoIterator<Item = PluginSetting>) -> Result<Self, PluginSettingsError> {
        let mut settings: Vec<PluginSetting> = settings.into_iter().collect();
        if settings.len() > Self::MAX_COUNT {
            return Err(PluginSettingsError::TooMany);
        }
        for setting in &settings {
            if !Self::is_valid_key(&setting.key) {
                return Err(PluginSettingsError::InvalidKey);
            }
            let hidden = |c: char| c.is_control() || is_invisible_format(c);
            if setting.value.len() > Self::MAX_VALUE_LEN || setting.value.chars().any(hidden) {
                return Err(PluginSettingsError::InvalidValue);
            }
        }
        settings.sort_by(|a, b| a.key.cmp(&b.key));
        if settings.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err(PluginSettingsError::DuplicateKey);
        }
        Ok(PluginSettings(settings))
    }

    fn is_valid_key(key: &str) -> bool {
        let bytes = key.as_bytes();
        bytes.len() <= Self::MAX_KEY_LEN
            && bytes.first().is_some_and(u8::is_ascii_lowercase)
            && bytes.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    }

    /// The value of `key`, if set.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|setting| setting.key == key).map(|setting| setting.value.as_str())
    }

    /// Every setting, sorted by key.
    pub fn iter(&self) -> impl Iterator<Item = &PluginSetting> {
        self.0.iter()
    }
}

impl TryFrom<Vec<PluginSetting>> for PluginSettings {
    type Error = PluginSettingsError;

    /// Only the canonical form: a stored list that isn't sorted by key is
    /// refused like any other broken rule, never reordered.
    fn try_from(settings: Vec<PluginSetting>) -> Result<Self, Self::Error> {
        if settings.windows(2).any(|pair| pair[0].key >= pair[1].key) {
            return Err(PluginSettingsError::DuplicateKey);
        }
        PluginSettings::new(settings)
    }
}

impl From<PluginSettings> for Vec<PluginSetting> {
    fn from(settings: PluginSettings) -> Self {
        settings.0
    }
}

/// Why [`PluginSettings`] were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginSettingsError {
    TooMany,
    InvalidKey,
    InvalidValue,
    /// A key comes twice (or, when decoded, out of order).
    DuplicateKey,
}

impl fmt::Display for PluginSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PluginSettingsError::TooMany => "a plugin login has too many settings",
            PluginSettingsError::InvalidKey => "not a valid name of a plugin setting",
            PluginSettingsError::InvalidValue => {
                "a plugin setting's value is too long or has control characters or invisible formatting"
            }
            PluginSettingsError::DuplicateKey => "a plugin setting comes twice or out of order",
        })
    }
}

impl std::error::Error for PluginSettingsError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(key: &str, value: &str) -> PluginSetting {
        PluginSetting { key: key.to_string(), value: value.to_string() }
    }

    #[test]
    fn plugin_ids_accept_lowercase_names_with_dashes_only() {
        for valid in ["a", "amex-de", "open-banking-io", "x2", &"a".repeat(PluginId::MAX_LEN)] {
            assert_eq!(PluginId::new(valid).map(String::from).as_deref(), Ok(valid), "{valid}");
        }
        for invalid in ["", "Amex", "2fa", "-a", "a_b", "a b", "a.b", "a/b", "ä", &"a".repeat(PluginId::MAX_LEN + 1)] {
            assert_eq!(PluginId::new(invalid), Err(PluginIdError), "{invalid}");
        }
    }

    #[test]
    fn plugin_ids_are_validated_when_decoded() {
        let id = PluginId::new("amex-de").unwrap();
        assert_eq!(postcard::from_bytes::<PluginId>(&postcard::to_stdvec(&id).unwrap()).unwrap(), id);
        assert!(postcard::from_bytes::<PluginId>(&postcard::to_stdvec("Amex DE").unwrap()).is_err());
    }

    #[test]
    fn the_longest_plugin_id_still_names_a_backend() {
        let id = PluginId::new(&"z".repeat(PluginId::MAX_LEN)).unwrap();
        assert_eq!(id.backend_id().as_str(), format!("plugin-{}", "z".repeat(PluginId::MAX_LEN)));
        assert_eq!(PluginId::new("amex-de").unwrap().backend_id().as_str(), "plugin-amex-de");
    }

    #[test]
    fn versions_are_ordered_as_numbers() {
        let version = |major, minor, patch| PluginVersion { major, minor, patch };
        assert!(version(1, 10, 0) > version(1, 9, 3));
        assert!(version(2, 0, 0) > version(1, 99, 99));
        assert!(version(1, 0, 1) > version(1, 0, 0));
        assert_eq!(version(1, 10, 0).to_string(), "1.10.0");
    }

    #[test]
    fn versions_are_read_only_in_their_one_form() {
        let version = |major, minor, patch| PluginVersion { major, minor, patch };
        assert_eq!(PluginVersion::parse("1.10.0"), Ok(version(1, 10, 0)));
        assert_eq!(PluginVersion::parse("0.0.0"), Ok(version(0, 0, 0)));
        assert_eq!(PluginVersion::parse("4294967295.0.7"), Ok(version(u32::MAX, 0, 7)));
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-rc1",
            "1.2.3+git",
            " 1.2.3",
            "1.2.3 ",
            "1..3",
            "1.-2.3",
            "+1.2.3",
            "4294967296.0.0",
            "1.2.٣",
        ] {
            assert_eq!(PluginVersion::parse(text), Err(PluginVersionError), "{text:?}");
        }
        assert_eq!(PluginVersion::parse(&version(7, 0, 12).to_string()), Ok(version(7, 0, 12)));
    }

    #[test]
    fn plugin_login_refs_are_the_prefix_and_22_url_safe_characters() {
        assert!(is_plugin_login_ref("p1.AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(is_plugin_login_ref("p1.Az09-_zZaa0123456789-_"));
        for text in [
            "",
            "p1.",
            "p1.AAAAAAAAAAAAAAAAAAAAA",
            "p1.AAAAAAAAAAAAAAAAAAAAAAA",
            "p2.AAAAAAAAAAAAAAAAAAAAAA",
            "P1.AAAAAAAAAAAAAAAAAAAAAA",
            "p1.AAAAAAAAAAAAAAAAAAAAA=",
            "p1.AAAAAAAAAAAAAAAAAAAAA+",
            "p1.AAAAAAAAAAAAAAAAAAAAA/",
            "p1.AAAAAAAAAAAAAAAAAAAAA.",
            "p1.AAAAAAAAAAAAAAAAAAAAAä",
            "x.p1.AAAAAAAAAAAAAAAAAAAAAA",
            "login",
        ] {
            assert!(!is_plugin_login_ref(text), "{text:?}");
        }
    }

    #[test]
    fn signer_debug_is_the_whole_hash_in_hex() {
        let mut hash = [0u8; 32];
        hash[0] = 0xAB;
        hash[31] = 0x01;
        let debug = format!("{:?}", SignerId::from_bytes(hash));
        assert_eq!(debug, format!("SignerId(ab{}01)", "00".repeat(30)));
    }

    #[test]
    fn settings_are_sorted_and_bounded() {
        let settings = PluginSettings::new([setting("user", "erika"), setting("region", "de")]).unwrap();
        let keys: Vec<&str> = settings.iter().map(|setting| setting.key.as_str()).collect();
        assert_eq!(keys, ["region", "user"]);
        assert_eq!(settings.get("user"), Some("erika"));
        assert_eq!(settings.get("password"), None);

        let many = (0..=PluginSettings::MAX_COUNT).map(|i| setting(&format!("k{i}"), ""));
        assert_eq!(PluginSettings::new(many), Err(PluginSettingsError::TooMany));
        let most = (0..PluginSettings::MAX_COUNT).map(|i| setting(&format!("k{i}"), ""));
        assert!(PluginSettings::new(most).is_ok());
        for key in ["", "User", "1st", "a.b", &"k".repeat(PluginSettings::MAX_KEY_LEN + 1)] {
            assert_eq!(PluginSettings::new([setting(key, "")]), Err(PluginSettingsError::InvalidKey), "{key}");
        }
        assert!(PluginSettings::new([setting(&"k".repeat(PluginSettings::MAX_KEY_LEN), "")]).is_ok());
        let long = "x".repeat(PluginSettings::MAX_VALUE_LEN);
        assert!(PluginSettings::new([setting("user", &long)]).is_ok());
        let longer = format!("{long}x");
        assert_eq!(PluginSettings::new([setting("user", &longer)]), Err(PluginSettingsError::InvalidValue));
        assert_eq!(PluginSettings::new([setting("user", "a\nb")]), Err(PluginSettingsError::InvalidValue));
        for hidden in ["erika\u{202E}", "er\u{200B}ika", "\u{2066}erika\u{2069}", "\u{FEFF}erika", "a\u{2028}b"] {
            assert_eq!(
                PluginSettings::new([setting("user", hidden)]),
                Err(PluginSettingsError::InvalidValue),
                "{hidden:?}"
            );
        }
        assert!(PluginSettings::new([setting("user", "Erika Müller-Lüdenscheidt")]).is_ok());
        assert_eq!(
            PluginSettings::new([setting("user", "a"), setting("user", "b")]),
            Err(PluginSettingsError::DuplicateKey)
        );
    }

    #[test]
    fn settings_are_checked_when_decoded() {
        let settings = PluginSettings::new([setting("region", "de"), setting("user", "erika")]).unwrap();
        let bytes = postcard::to_stdvec(&settings).unwrap();
        assert_eq!(postcard::from_bytes::<PluginSettings>(&bytes).unwrap(), settings);

        let unsorted = postcard::to_stdvec(&vec![setting("user", "erika"), setting("region", "de")]).unwrap();
        assert!(postcard::from_bytes::<PluginSettings>(&unsorted).is_err());
        let control = postcard::to_stdvec(&vec![setting("user", "a\u{7}")]).unwrap();
        assert!(postcard::from_bytes::<PluginSettings>(&control).is_err());
        let bidi = postcard::to_stdvec(&vec![setting("user", "a\u{202E}")]).unwrap();
        assert!(postcard::from_bytes::<PluginSettings>(&bidi).is_err());
    }
}
