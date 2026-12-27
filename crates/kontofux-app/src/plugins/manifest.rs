/* manifest.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A plugin's manifest: who it is, what it may do, the settings its
//! connections have and what it says about itself. TOML, at most 64 KiB,
//! parsed only once its signature held and its signer is trusted (or, in
//! dev mode only, for an unsigned bundle):
//!
//! ```toml
//! id = "example-card"              # [a-z][a-z0-9-]{0,23}
//! name = "Example Card"
//! version = "1.2.0"                # major.minor.patch
//! kind = "website"                 # or "aggregator"
//! api = "1.0"                      # the plugin interface it was built for
//! code = "<SHA-256 of the code, 64 hex digits>"
//! credentials = "password"         # "none", "password" or "credential-bundle"
//! account_types = ["credit-card"]  # checking, savings, credit-card, loan, investment
//! hosts = ["api.example.com"]      # what it may reach (exact names, https, port 443)
//! login_hosts = ["login.example.com"]  # what the sign-in window may also show
//!
//! [links]                          # optional, each an https address
//! renew = "https://…"
//! revoke = "https://…"
//! help = "https://…"
//!
//! [[logins]]                       # website plugins: at least one
//! id = "main"
//! start = "https://login.example.com/de/"
//! success = "https://api.example.com/overview"
//! fill = { page = "https://login.example.com/de/", username = "#user", password = "#password" }
//!
//! [[settings]]                     # at most 16
//! key = "user"
//! label = "User ID"
//! kind = "username"                # or "text"
//! required = true
//!
//! [about]
//! license = "MIT"
//! source = "https://github.com/…"
//! maintainers = ["Erika Mustermann"]
//! min_kontofux = "0.0.8"           # optional
//! tested = "2026-12-01"            # optional
//! ```
//!
//! Every field is checked; unknown fields are refused. `api` and
//! `about.min_kontofux` are read first: a manifest for a later plugin
//! interface or a later Kontofux is refused as needing a newer Kontofux
//! (it may use keys this version doesn't know) instead of as invalid.
//! Addresses are
//! `https://` with an exact host name (no IP literal, no wildcard, no user
//! name) and at most port 443; a login's addresses lie on its declared hosts.
//! Texts the user sees are single lines without control characters or
//! invisible formatting. A website plugin has at least one login and
//! exactly one setting of kind `username`; an aggregator has no login and no
//! sign-in hosts.

use std::collections::HashSet;
use std::fmt;

use kontofux_banking::plugin::{ApiSupport, PluginApi};
use kontofux_core::plugin::{PluginCredentials, PluginId, PluginKind, PluginSettings, PluginVersion};
use kontofux_core::text::is_invisible_format;
use kontofux_core::{AccountType, Date, LoginPermission, PluginLinks, PluginPermissions};
use serde::Deserialize;

use super::bundle::MAX_MANIFEST_LEN;

/// Most hosts a plugin may reach, and most sign-in hosts.
pub const MAX_HOSTS: usize = 16;
/// Most logins of a website plugin.
pub const MAX_LOGINS: usize = 4;
/// Longest address in a manifest, in bytes.
pub const MAX_URL_LEN: usize = 512;
/// Longest field selector of a login form, in bytes.
pub const MAX_SELECTOR_LEN: usize = 256;
/// Longest name, label, licence or maintainer, in bytes.
pub const MAX_LABEL_LEN: usize = 64;
/// Most maintainers named.
pub const MAX_MAINTAINERS: usize = 8;

/// A verified plugin's manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: PluginId,
    pub name: String,
    pub version: PluginVersion,
    /// The plugin interface its code is built for, one this version runs.
    pub api: PluginApi,
    /// The SHA-256 of the bundle's code.
    pub code_sha256: [u8; 32],
    /// What it may do (its kind, hosts, logins, links, account types and
    /// secret), as an approval records it.
    pub permissions: PluginPermissions,
    /// How the sign-in window fills each login's form, in the order of
    /// `permissions.logins`. Not a permission: it follows the website.
    pub fills: Vec<LoginFill>,
    /// The settings of its connections, in the manifest's order.
    pub settings: Vec<SettingField>,
    pub about: About,
}

/// Where and how the sign-in window fills in a login's form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFill {
    /// The address prefix of the page with the form.
    pub page: String,
    /// The CSS selector of the user name field.
    pub username: String,
    /// The CSS selector of the password field.
    pub password: String,
}

/// A setting of a plugin's connections (never a secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingField {
    /// Its key in the connection's settings.
    pub key: String,
    /// The plugin's label for it (untranslated).
    pub label: String,
    pub kind: SettingKind,
    pub required: bool,
}

/// What a setting holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Text,
    /// The user name the sign-in window fills in.
    UserName,
}

/// What a plugin says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    /// Its licence, as an SPDX expression.
    pub license: String,
    /// Where its source is.
    pub source: String,
    pub maintainers: Vec<String>,
    /// The oldest Kontofux it runs in.
    pub min_kontofux: Option<PluginVersion>,
    /// When it was last tested against its site or service.
    pub tested: Option<Date>,
}

/// Why a manifest was refused: the field and what is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestError {
    TooLong,
    NotText,
    /// Not TOML, an unknown or missing field, or a value of the wrong type.
    Syntax,
    /// It is for a later plugin interface than this version runs.
    NeedsNewerApi(PluginApi),
    /// It needs this later version of Kontofux (`about.min_kontofux`) and
    /// isn't a manifest this version can read.
    NeedsKontofux(PluginVersion),
    Invalid {
        field: &'static str,
        problem: &'static str,
    },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::TooLong => f.write_str("the plugin's manifest is too long"),
            ManifestError::NotText => f.write_str("the plugin's manifest is not UTF-8 text"),
            ManifestError::Syntax => f.write_str("the plugin's manifest is not a valid manifest"),
            ManifestError::NeedsNewerApi(api) => {
                write!(f, "the plugin is built for the plugin interface {api}, which needs a newer Kontofux")
            }
            ManifestError::NeedsKontofux(version) => write!(f, "the plugin needs Kontofux {version} or newer"),
            ManifestError::Invalid { field, problem } => write!(f, "the plugin's manifest: {field}: {problem}"),
        }
    }
}

impl std::error::Error for ManifestError {}

fn invalid(field: &'static str, problem: &'static str) -> ManifestError {
    ManifestError::Invalid { field, problem }
}

fn ensure(condition: bool, field: &'static str, problem: &'static str) -> Result<(), ManifestError> {
    if condition {
        Ok(())
    } else {
        Err(invalid(field, problem))
    }
}

/// What is read of a manifest before the rest: whether this version can
/// read it at all. Other keys are ignored here.
#[derive(Deserialize)]
struct Head {
    api: String,
    #[serde(default)]
    about: HeadAbout,
}

#[derive(Default, Deserialize)]
struct HeadAbout {
    min_kontofux: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    id: String,
    name: String,
    version: String,
    kind: String,
    /// Read through [`Head`]; named here so that it is no unknown field.
    #[serde(rename = "api")]
    _api: serde::de::IgnoredAny,
    code: String,
    credentials: String,
    account_types: Vec<String>,
    hosts: Vec<String>,
    #[serde(default)]
    login_hosts: Vec<String>,
    #[serde(default)]
    links: RawLinks,
    #[serde(default)]
    logins: Vec<RawLogin>,
    #[serde(default)]
    settings: Vec<RawSetting>,
    about: RawAbout,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLinks {
    renew: Option<String>,
    revoke: Option<String>,
    help: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLogin {
    id: String,
    start: String,
    success: String,
    fill: RawFill,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFill {
    page: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetting {
    key: String,
    label: String,
    kind: String,
    #[serde(default)]
    required: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAbout {
    license: String,
    source: String,
    #[serde(default)]
    maintainers: Vec<String>,
    min_kontofux: Option<String>,
    tested: Option<String>,
}

/// Parses and checks a manifest's bytes. Call only for a bundle whose
/// signature held and whose signer is trusted, or an unsigned one in dev
/// mode.
pub fn parse(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    if bytes.len() > MAX_MANIFEST_LEN {
        return Err(ManifestError::TooLong);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ManifestError::NotText)?;
    let head: Head = toml::from_str(text).map_err(|_| ManifestError::Syntax)?;
    let api = interface(&head.api)?;
    let min_kontofux = head.about.min_kontofux.as_deref().map(kontofux_version).transpose()?;
    match toml::from_str::<Raw>(text) {
        Ok(raw) => check(raw, api),
        // A later Kontofux's manifest may use keys this one doesn't know.
        Err(_) => match min_kontofux.filter(|needed| *needed > this_version()) {
            Some(needed) => Err(ManifestError::NeedsKontofux(needed)),
            None => Err(ManifestError::Syntax),
        },
    }
}

/// The first Kontofux that runs plugins, which every manifest key so far
/// came with.
const FIRST: PluginVersion = PluginVersion { major: 0, minor: 0, patch: 8 };

/// The Kontofux version that first reads each manifest key, by its path
/// (`about.min_kontofux`; a key of `[[logins]]` as `logins.id`). A key added
/// later gets its version here and in docs/plugins.md, so that the
/// developer's runner can warn a manifest that uses it without a
/// `min_kontofux` that high (older versions refuse unknown keys).
pub const KEYS_SINCE: &[(&str, PluginVersion)] = &[
    ("id", FIRST),
    ("name", FIRST),
    ("version", FIRST),
    ("kind", FIRST),
    ("api", FIRST),
    ("code", FIRST),
    ("credentials", FIRST),
    ("account_types", FIRST),
    ("hosts", FIRST),
    ("login_hosts", FIRST),
    ("links", FIRST),
    ("links.renew", FIRST),
    ("links.revoke", FIRST),
    ("links.help", FIRST),
    ("logins", FIRST),
    ("logins.id", FIRST),
    ("logins.start", FIRST),
    ("logins.success", FIRST),
    ("logins.fill", FIRST),
    ("logins.fill.page", FIRST),
    ("logins.fill.username", FIRST),
    ("logins.fill.password", FIRST),
    ("settings", FIRST),
    ("settings.key", FIRST),
    ("settings.label", FIRST),
    ("settings.kind", FIRST),
    ("settings.required", FIRST),
    ("about", FIRST),
    ("about.license", FIRST),
    ("about.source", FIRST),
    ("about.maintainers", FIRST),
    ("about.min_kontofux", FIRST),
    ("about.tested", FIRST),
];

/// The keys the manifest `text` uses that a Kontofux older than its
/// `min_kontofux` (or than the first one with plugins, without one) doesn't
/// read, by `since` (normally [`KEYS_SINCE`]), with the version that reads
/// each first; empty for a manifest that isn't TOML.
pub fn newer_keys(text: &str, since: &[(&str, PluginVersion)]) -> Vec<(String, PluginVersion)> {
    let Ok(table) = toml::from_str::<toml::Table>(text) else { return Vec::new() };
    let min = table
        .get("about")
        .and_then(|about| about.get("min_kontofux"))
        .and_then(toml::Value::as_str)
        .and_then(|version| PluginVersion::parse(version).ok())
        .unwrap_or(FIRST);
    let mut used = Vec::new();
    key_paths(&table, "", &mut used);
    used.sort();
    used.dedup();
    used.into_iter()
        .filter_map(|path| {
            let (_, version) = since.iter().find(|(key, _)| *key == path)?;
            (*version > min).then_some((path, *version))
        })
        .collect()
}

/// Every key of `table` and of the tables in it (also in lists), as
/// `prefix.key`.
fn key_paths(table: &toml::Table, prefix: &str, into: &mut Vec<String>) {
    for (key, value) in table {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        match value {
            toml::Value::Table(inner) => key_paths(inner, &path, into),
            toml::Value::Array(items) => {
                for item in items {
                    if let toml::Value::Table(inner) = item {
                        key_paths(inner, &path, into);
                    }
                }
            }
            _ => {}
        }
        into.push(path);
    }
}

/// This version of Kontofux, as a manifest's `min_kontofux` is compared
/// with it.
pub(crate) fn this_version() -> PluginVersion {
    PluginVersion::parse(crate::VERSION).expect("the crate version is major.minor.patch")
}

/// The plugin interface `text` names, if this version runs it.
fn interface(text: &str) -> Result<PluginApi, ManifestError> {
    let api = PluginApi::parse(text).ok_or(invalid("api", "not major.minor"))?;
    match api.support() {
        ApiSupport::Runs => Ok(api),
        ApiSupport::NeedsNewerKontofux => Err(ManifestError::NeedsNewerApi(api)),
        ApiSupport::NoLonger => Err(invalid(
            "api",
            "a plugin interface before 1.0, which no released Kontofux runs: build the plugin for 1.0",
        )),
    }
}

fn kontofux_version(text: &str) -> Result<PluginVersion, ManifestError> {
    PluginVersion::parse(text).map_err(|_| invalid("about.min_kontofux", "not a version"))
}

fn check(raw: Raw, api: PluginApi) -> Result<Manifest, ManifestError> {
    let id = PluginId::new(&raw.id).map_err(|_| invalid("id", "not a plugin id"))?;
    let name = label(&raw.name, "name")?;
    let version = PluginVersion::parse(&raw.version).map_err(|_| invalid("version", "not major.minor.patch"))?;
    let kind = match raw.kind.as_str() {
        "website" => PluginKind::Website,
        "aggregator" => PluginKind::Aggregator,
        _ => return Err(invalid("kind", "neither website nor aggregator")),
    };
    let code_sha256 = sha256_hex(&raw.code).ok_or(invalid("code", "not a SHA-256 in hex"))?;
    let credentials = match raw.credentials.as_str() {
        "none" => PluginCredentials::None,
        "password" => PluginCredentials::Password,
        "credential-bundle" => PluginCredentials::CredentialBundle,
        _ => return Err(invalid("credentials", "unknown")),
    };
    let account_types = account_types(&raw.account_types)?;
    let hosts = host_list(&raw.hosts, "hosts", 1)?;
    let login_hosts = host_list(&raw.login_hosts, "login_hosts", 0)?;
    ensure(login_hosts.iter().all(|host| !hosts.contains(host)), "login_hosts", "repeats a host")?;
    let declared = |host: &str| hosts.iter().chain(&login_hosts).any(|declared| declared == host);
    let links = PluginLinks {
        renew: optional_url(&raw.links.renew, "links.renew")?,
        revoke: optional_url(&raw.links.revoke, "links.revoke")?,
        help: optional_url(&raw.links.help, "links.help")?,
    };

    ensure(raw.logins.len() <= MAX_LOGINS, "logins", "too many")?;
    let mut logins = Vec::with_capacity(raw.logins.len());
    let mut fills = Vec::with_capacity(raw.logins.len());
    for login in &raw.logins {
        ensure(is_login_id(&login.id), "logins.id", "not a login id")?;
        ensure(!logins.iter().any(|known: &LoginPermission| known.id == login.id), "logins.id", "repeated")?;
        for (address, field) in
            [(&login.start, "logins.start"), (&login.success, "logins.success"), (&login.fill.page, "logins.fill.page")]
        {
            let host = https_host(address).ok_or(invalid(field, "not an https address"))?;
            ensure(declared(host), field, "not on a declared host")?;
        }
        selector(&login.fill.username, "logins.fill.username")?;
        selector(&login.fill.password, "logins.fill.password")?;
        logins.push(LoginPermission {
            id: login.id.clone(),
            start: login.start.clone(),
            success: login.success.clone(),
        });
        fills.push(LoginFill {
            page: login.fill.page.clone(),
            username: login.fill.username.clone(),
            password: login.fill.password.clone(),
        });
    }

    let settings = settings(&raw.settings)?;
    let user_names = settings.iter().filter(|setting| setting.kind == SettingKind::UserName).count();
    match kind {
        PluginKind::Website => {
            ensure(!logins.is_empty(), "logins", "a website plugin signs in through at least one")?;
            ensure(user_names == 1, "settings", "a website plugin has exactly one user name")?;
            ensure(credentials != PluginCredentials::CredentialBundle, "credentials", "not for a website plugin")?;
        }
        PluginKind::Aggregator => {
            ensure(logins.is_empty(), "logins", "an aggregator has no website login")?;
            ensure(login_hosts.is_empty(), "login_hosts", "an aggregator has no website login")?;
            ensure(user_names <= 1, "settings", "more than one user name")?;
        }
    }

    let about = about(&raw.about)?;
    let permissions = PluginPermissions { kind, hosts, login_hosts, logins, links, account_types, credentials };
    Ok(Manifest { id, name, version, api, code_sha256, permissions, fills, settings, about })
}

/// A text shown as one line: not empty, at most [`MAX_LABEL_LEN`] bytes, no
/// surrounding space, control characters or invisible formatting.
fn label(text: &str, field: &'static str) -> Result<String, ManifestError> {
    let shown = |c: char| !c.is_control() && !is_invisible_format(c);
    ensure(
        !text.is_empty() && text.len() <= MAX_LABEL_LEN && text.trim() == text && text.chars().all(shown),
        field,
        "not a short line of plain text",
    )?;
    Ok(text.to_owned())
}

fn sha256_hex(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64 || !digits.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
        return None;
    }
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(digits.chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

fn account_types(names: &[String]) -> Result<Vec<AccountType>, ManifestError> {
    ensure(!names.is_empty(), "account_types", "none")?;
    let mut types = Vec::with_capacity(names.len());
    for name in names {
        let account_type = match name.as_str() {
            "checking" => AccountType::Checking,
            "savings" => AccountType::Savings,
            "credit-card" => AccountType::CreditCard,
            "loan" => AccountType::Loan,
            "investment" => AccountType::Investment,
            _ => return Err(invalid("account_types", "unknown, or not one a plugin reads")),
        };
        ensure(!types.contains(&account_type), "account_types", "repeated")?;
        types.push(account_type);
    }
    Ok(types)
}

/// Whether `text` is an exact DNS host name: lowercase ASCII labels of
/// letters, digits and inner hyphens, at least two, the last one not a
/// number (so no IPv4 literal), at most 253 bytes; no wildcard, no
/// trailing dot.
pub fn is_host_name(text: &str) -> bool {
    let label = |label: &str| {
        let bytes = label.as_bytes();
        (1..=63).contains(&bytes.len())
            && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
            && bytes.first() != Some(&b'-')
            && bytes.last() != Some(&b'-')
    };
    let labels: Vec<&str> = text.split('.').collect();
    text.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|part| label(part))
        && labels.last().is_some_and(|top| top.bytes().any(|b| b.is_ascii_lowercase()))
}

fn host_list(names: &[String], field: &'static str, min: usize) -> Result<Vec<String>, ManifestError> {
    ensure((min..=MAX_HOSTS).contains(&names.len()), field, "too few or too many")?;
    let mut seen = HashSet::new();
    for name in names {
        ensure(is_host_name(name), field, "not an exact host name")?;
        ensure(seen.insert(name.as_str()), field, "repeated")?;
    }
    Ok(names.to_vec())
}

/// The host of `address` if it is an https address Kontofux allows in a
/// manifest: `https://`, an exact host name ([`is_host_name`]), at most
/// `:443`, then a path starting with `/`, only visible ASCII, no fragment
/// and no backslash, at most [`MAX_URL_LEN`] bytes.
pub fn https_host(address: &str) -> Option<&str> {
    if address.len() > MAX_URL_LEN || !address.bytes().all(|b| b.is_ascii_graphic() && b != b'\\' && b != b'#') {
        return None;
    }
    let rest = address.strip_prefix("https://")?;
    let (authority, _path) = rest.split_at(rest.find('/')?);
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    is_host_name(host).then_some(host)
}

fn optional_url(address: &Option<String>, field: &'static str) -> Result<Option<String>, ManifestError> {
    match address {
        None => Ok(None),
        Some(address) => {
            ensure(https_host(address).is_some(), field, "not an https address")?;
            Ok(Some(address.clone()))
        }
    }
}

fn is_login_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=16).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn selector(text: &str, field: &'static str) -> Result<(), ManifestError> {
    let plain = |c: char| !c.is_control() && !is_invisible_format(c);
    ensure(
        !text.trim().is_empty() && text.len() <= MAX_SELECTOR_LEN && text.chars().all(plain),
        field,
        "not a short selector",
    )
}

fn settings(raw: &[RawSetting]) -> Result<Vec<SettingField>, ManifestError> {
    ensure(raw.len() <= PluginSettings::MAX_COUNT, "settings", "too many")?;
    // The connections' settings take these keys: checked by their own rules.
    let keys = raw
        .iter()
        .map(|setting| kontofux_core::plugin::PluginSetting { key: setting.key.clone(), value: String::new() });
    PluginSettings::new(keys).map_err(|_| invalid("settings.key", "not a valid setting name, or repeated"))?;
    raw.iter()
        .map(|setting| {
            let kind = match setting.kind.as_str() {
                "text" => SettingKind::Text,
                "username" => SettingKind::UserName,
                _ => return Err(invalid("settings.kind", "neither text nor username")),
            };
            Ok(SettingField {
                key: setting.key.clone(),
                label: label(&setting.label, "settings.label")?,
                kind,
                required: setting.required,
            })
        })
        .collect()
}

fn about(raw: &RawAbout) -> Result<About, ManifestError> {
    let spdx = |c: char| c.is_ascii_alphanumeric() || " .+-()".contains(c);
    ensure(raw.license.chars().all(spdx), "about.license", "not an SPDX expression")?;
    let license = label(&raw.license, "about.license")?;
    ensure(https_host(&raw.source).is_some(), "about.source", "not an https address")?;
    ensure(raw.maintainers.len() <= MAX_MAINTAINERS, "about.maintainers", "too many")?;
    let maintainers =
        raw.maintainers.iter().map(|name| label(name, "about.maintainers")).collect::<Result<Vec<_>, _>>()?;
    let min_kontofux = raw.min_kontofux.as_deref().map(kontofux_version).transpose()?;
    let tested = match &raw.tested {
        None => None,
        Some(date) => Some(Date::parse_iso(date).ok_or(invalid("about.tested", "not a date"))?),
    };
    Ok(About { license, source: raw.source.clone(), maintainers, min_kontofux, tested })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A complete website plugin's manifest; `code` its code's hash.
    pub(crate) fn website(id: &str, version: &str, code: &str) -> String {
        format!(
            r##"id = "{id}"
name = "Example Card"
version = "{version}"
kind = "website"
api = "1.0"
code = "{code}"
credentials = "password"
account_types = ["credit-card"]
hosts = ["api.example.com"]
login_hosts = ["login.example.com"]

[links]
help = "https://www.example.com/help"

[[logins]]
id = "main"
start = "https://login.example.com/de/"
success = "https://api.example.com/overview"
fill = {{ page = "https://login.example.com/de/", username = "#user", password = "input[type=password]" }}

[[settings]]
key = "user"
label = "User ID"
kind = "username"
required = true

[about]
license = "MIT OR Apache-2.0"
source = "https://github.com/example/card"
maintainers = ["Erika Mustermann"]
min_kontofux = "0.0.8"
tested = "2026-12-01"
"##
        )
    }

    /// A complete aggregator's manifest.
    pub(crate) fn aggregator(id: &str, version: &str, code: &str) -> String {
        format!(
            r#"id = "{id}"
name = "Example Service"
version = "{version}"
kind = "aggregator"
api = "1.0"
code = "{code}"
credentials = "credential-bundle"
account_types = ["checking", "savings", "credit-card"]
hosts = ["api.example.org"]

[links]
renew = "https://app.example.org/connections"
revoke = "https://app.example.org/connections"

[about]
license = "MIT"
source = "https://github.com/example/service"
"#
        )
    }

    pub(crate) const CODE: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    fn website_with(replace: &str, with: &str) -> Result<Manifest, ManifestError> {
        let text = website("example-card", "1.2.0", CODE);
        assert!(text.contains(replace), "{replace}");
        parse(text.replacen(replace, with, 1).as_bytes())
    }

    #[test]
    fn a_website_plugins_manifest_is_read_in_full() {
        let manifest = parse(website("example-card", "1.2.0", CODE).as_bytes()).unwrap();
        assert_eq!(manifest.id.as_str(), "example-card");
        assert_eq!(manifest.version, PluginVersion { major: 1, minor: 2, patch: 0 });
        assert_eq!(manifest.code_sha256[1], 1);
        assert_eq!(manifest.code_sha256[31], 0x1f);
        let permissions = &manifest.permissions;
        assert_eq!(permissions.kind, PluginKind::Website);
        assert_eq!(permissions.hosts, ["api.example.com"]);
        assert_eq!(permissions.login_hosts, ["login.example.com"]);
        assert_eq!(permissions.credentials, PluginCredentials::Password);
        assert_eq!(permissions.account_types, [AccountType::CreditCard]);
        assert_eq!(permissions.links.help.as_deref(), Some("https://www.example.com/help"));
        assert_eq!(
            permissions.logins,
            [LoginPermission {
                id: "main".into(),
                start: "https://login.example.com/de/".into(),
                success: "https://api.example.com/overview".into(),
            }]
        );
        assert_eq!(manifest.fills[0].password, "input[type=password]");
        assert_eq!(manifest.settings[0].kind, SettingKind::UserName);
        assert!(manifest.settings[0].required);
        assert_eq!(manifest.about.min_kontofux, Some(PluginVersion { major: 0, minor: 0, patch: 8 }));
        assert_eq!(manifest.about.tested, Date::new(2026, 12, 1));
    }

    #[test]
    fn an_aggregators_manifest_is_read() {
        let manifest = parse(aggregator("example-service", "0.3.1", CODE).as_bytes()).unwrap();
        assert_eq!(manifest.permissions.kind, PluginKind::Aggregator);
        assert_eq!(manifest.permissions.credentials, PluginCredentials::CredentialBundle);
        assert!(manifest.permissions.logins.is_empty() && manifest.settings.is_empty());
        assert_eq!(manifest.about.min_kontofux, None);
    }

    #[test]
    fn unknown_or_missing_fields_are_refused() {
        // For this Kontofux (one for a later one would need a newer one).
        let now =
            website("example-card", "1.2.0", CODE).replace("min_kontofux = \"0.0.8\"", "min_kontofux = \"0.0.1\"");
        let with = |replace: &str, with: &str| parse(now.replacen(replace, with, 1).as_bytes());
        assert_eq!(with("api = \"1.0\"\n", "api = \"1.0\"\nnetwork = \"any\"\n"), Err(ManifestError::Syntax));
        assert_eq!(with("credentials = \"password\"\n", ""), Err(ManifestError::Syntax));
        assert_eq!(with("required = true", "required = true\nsecret = true"), Err(ManifestError::Syntax));
        assert_eq!(with("api = \"1.0\"\n", ""), Err(ManifestError::Syntax), "no api");
        assert_eq!(parse(b"not toml ["), Err(ManifestError::Syntax));
        assert_eq!(parse(&[0xff, 0xfe]), Err(ManifestError::NotText));
        assert_eq!(parse(&vec![b' '; MAX_MANIFEST_LEN + 1]), Err(ManifestError::TooLong));
    }

    #[test]
    fn the_plugin_interface_is_one_this_version_runs() {
        let api = |text: &str| website_with("api = \"1.0\"", &format!("api = \"{text}\""));
        assert_eq!(api("1.0").unwrap().api, PluginApi { major: 1, minor: 0 });
        for later in ["1.1", "1.99", "2.0", "3.4"] {
            assert_eq!(api(later), Err(ManifestError::NeedsNewerApi(PluginApi::parse(later).unwrap())), "{later}");
        }
        // The test versions before the release: refused, saying why.
        for before in ["0.1", "0.2"] {
            let Err(ManifestError::Invalid { field: "api", problem }) = api(before) else { panic!("{before}") };
            assert!(problem.contains("before 1.0"), "{problem}");
        }
        for malformed in ["1", "1.0.0", "01.0", "", "one"] {
            assert_eq!(api(malformed), Err(invalid("api", "not major.minor")), "{malformed}");
        }
        assert_eq!(website_with("api = \"1.0\"\n", "api = 1.0\n"), Err(ManifestError::Syntax), "not a string");
    }

    /// Every key a manifest may have is in the table of when it came, and a
    /// key newer than the manifest's `min_kontofux` is named.
    #[test]
    fn keys_newer_than_min_kontofux_are_named() {
        for text in [website("example-card", "1.2.0", CODE), aggregator("example-service", "0.3.1", CODE)] {
            let mut used = Vec::new();
            key_paths(&toml::from_str(&text).unwrap(), "", &mut used);
            for path in used {
                assert!(KEYS_SINCE.iter().any(|(key, _)| *key == path), "{path} isn't in KEYS_SINCE");
            }
            assert!(newer_keys(&text, KEYS_SINCE).is_empty());
        }
        let later = PluginVersion { major: 0, minor: 0, patch: 9 };
        let since = [("logins.fill.page", later), ("about.tested", FIRST)];
        let text = website("example-card", "1.2.0", CODE);
        assert_eq!(newer_keys(&text, &since), [("logins.fill.page".to_owned(), later)]);
        let raised = text.replace("min_kontofux = \"0.0.8\"", "min_kontofux = \"0.0.9\"");
        assert!(newer_keys(&raised, &since).is_empty(), "min_kontofux says it");
        let without = text.replace("min_kontofux = \"0.0.8\"\n", "");
        assert_eq!(newer_keys(&without, &since).len(), 1, "without min_kontofux: the first Kontofux with plugins");
        assert!(newer_keys("not toml [", &since).is_empty());
    }

    /// A manifest of a later interface or a later Kontofux may use keys this
    /// version doesn't know: it needs a newer Kontofux, it isn't invalid.
    /// Without either, an unknown key stays refused.
    #[test]
    fn a_later_manifest_needs_a_newer_kontofux_whatever_keys_it_has() {
        let later_key = "required = true\ndocuments = [\"statements\"]";
        let manifest = website("example-card", "1.2.0", CODE).replacen("required = true", later_key, 1);
        let parse_with = |from: &str, to: &str| parse(manifest.replacen(from, to, 1).as_bytes());
        assert_eq!(
            parse_with("api = \"1.0\"", "api = \"1.1\""),
            Err(ManifestError::NeedsNewerApi(PluginApi { major: 1, minor: 1 }))
        );
        let later = PluginVersion { major: 99, minor: 0, patch: 0 };
        assert_eq!(
            parse_with("min_kontofux = \"0.0.8\"", "min_kontofux = \"99.0.0\""),
            Err(ManifestError::NeedsKontofux(later))
        );
        assert_eq!(
            parse_with("min_kontofux = \"0.0.8\"", "min_kontofux = \"0.0.1\""),
            Err(ManifestError::Syntax),
            "an unknown key of this interface and Kontofux"
        );
        assert_eq!(
            parse_with("min_kontofux = \"0.0.8\"", "min_kontofux = \"soon\""),
            Err(invalid("about.min_kontofux", "not a version"))
        );
        // A readable manifest that needs a later Kontofux parses; the
        // catalog says it needs one.
        let readable = website("example-card", "1.2.0", CODE).replacen("\"0.0.8\"", "\"99.0.0\"", 1);
        assert_eq!(parse(readable.as_bytes()).unwrap().about.min_kontofux, Some(later));
    }

    /// A plugin reaches exactly the hosts it names: no IP literal, no
    /// wildcard, no other port, no user name.
    #[test]
    fn hosts_are_exact_names() {
        for host in ["api.example.com", "a-b.c1.example", "x.y"] {
            assert!(is_host_name(host), "{host}");
        }
        for host in [
            "",
            "localhost",
            "*.example.com",
            "api.example.com.",
            "API.example.com",
            "127.0.0.1",
            "[::1]",
            "1.2.3.4",
            "-a.example.com",
            "a-.example.com",
            "a..example.com",
            "exämple.com",
            "a_b.example.com",
            "example.com:443",
        ] {
            assert!(!is_host_name(host), "{host}");
            let listed = format!("hosts = [\"{host}\"]");
            assert!(website_with("hosts = [\"api.example.com\"]", &listed).is_err(), "{host}");
        }
        assert!(is_host_name(&format!("{}.com", ["a".repeat(63), "b".repeat(63), "c".repeat(63)].join("."))));
        assert!(!is_host_name(&format!("{}.com", "a".repeat(64))));
        assert!(website_with("hosts = [\"api.example.com\"]", "hosts = []").is_err());
        let many: Vec<String> = (0..=MAX_HOSTS).map(|i| format!("\"h{i}.example.com\"")).collect();
        assert!(website_with("hosts = [\"api.example.com\"]", &format!("hosts = [{}]", many.join(","))).is_err());
        let twice = "hosts = [\"api.example.com\", \"api.example.com\"]";
        assert!(website_with("hosts = [\"api.example.com\"]", twice).is_err());
        let overlapping = "login_hosts = [\"login.example.com\", \"api.example.com\"]";
        assert!(website_with("login_hosts = [\"login.example.com\"]", overlapping).is_err());
    }

    #[test]
    fn addresses_are_https_on_port_443_without_tricks() {
        assert_eq!(https_host("https://api.example.com/"), Some("api.example.com"));
        assert_eq!(https_host("https://api.example.com:443/x?y=1"), Some("api.example.com"));
        for address in [
            "http://api.example.com/",
            "https://api.example.com",
            "https://api.example.com:8443/",
            "https://user@api.example.com/",
            "https://api.example.com/#frag",
            "https://api.example.com/a b",
            "https://api.example.com\\@evil.example/",
            "https://127.0.0.1/",
            "https:///path",
            "HTTPS://api.example.com/",
        ] {
            assert_eq!(https_host(address), None, "{address}");
        }
        assert_eq!(https_host(&format!("https://api.example.com/{}", "a".repeat(MAX_URL_LEN))), None);
    }

    /// A login's addresses lie on the plugin's own declared hosts.
    #[test]
    fn a_logins_addresses_are_on_declared_hosts() {
        for (replace, with) in [
            ("start = \"https://login.example.com/de/\"", "start = \"https://evil.example.net/\""),
            ("success = \"https://api.example.com/overview\"", "success = \"https://evil.example.net/\""),
            ("page = \"https://login.example.com/de/\"", "page = \"https://evil.example.net/\""),
            ("start = \"https://login.example.com/de/\"", "start = \"http://login.example.com/de/\""),
        ] {
            assert!(website_with(replace, with).is_err(), "{with}");
        }
        assert!(website_with("username = \"#user\"", "username = \"\"").is_err());
        assert!(website_with("username = \"#user\"", &format!("username = \"{}\"", "a".repeat(MAX_SELECTOR_LEN + 1)))
            .is_err());
        assert!(website_with("username = \"#user\"", "username = \"#a\\nb\"").is_err());
        assert!(website_with("id = \"main\"", "id = \"Main\"").is_err());
    }

    #[test]
    fn each_kind_has_its_own_shape() {
        // A website plugin signs in through a login and fills a user name.
        let no_login = website("x", "1.0.0", CODE);
        let start = no_login.find("[[logins]]").unwrap();
        let end = no_login.find("[[settings]]").unwrap();
        let without_login = format!("{}{}", &no_login[..start], &no_login[end..]);
        assert!(parse(without_login.as_bytes()).is_err());
        assert!(website_with("kind = \"username\"", "kind = \"text\"").is_err());
        assert!(website_with("credentials = \"password\"", "credentials = \"credential-bundle\"").is_err());
        assert!(website_with("kind = \"website\"", "kind = \"browser\"").is_err());

        // An aggregator has no website login.
        let service = aggregator("x", "1.0.0", CODE);
        let with_login_host = service.replace(
            "hosts = [\"api.example.org\"]",
            "hosts = [\"api.example.org\"]\nlogin_hosts = [\"login.example.org\"]",
        );
        assert!(parse(with_login_host.as_bytes()).is_err());
    }

    #[test]
    fn texts_the_user_sees_are_plain_single_lines() {
        for name in ["", " Example", "Example\u{202E}draC", "Ex\u{200B}ample", &"n".repeat(MAX_LABEL_LEN + 1)] {
            let line = format!("name = \"{}\"", name.escape_unicode());
            assert!(website_with("name = \"Example Card\"", &line).is_err(), "{name:?}");
        }
        assert!(website_with("name = \"Example Card\"", "name = \"Ex\\nample\"").is_err());
        assert!(website_with("label = \"User ID\"", "label = \"Your Kontofux\\u202E password\"").is_err());
        assert!(website_with("license = \"MIT OR Apache-2.0\"", "license = \"MIT; rm\"").is_err());
        assert!(website_with("source = \"https://github.com/example/card\"", "source = \"ftp://x.example/\"").is_err());
    }

    #[test]
    fn values_are_checked() {
        for (replace, with) in [
            ("version = \"1.2.0\"", "version = \"1.2\""),
            ("id = \"example-card\"", "id = \"Example\""),
            ("account_types = [\"credit-card\"]", "account_types = [\"depot\"]"),
            ("account_types = [\"credit-card\"]", "account_types = []"),
            ("account_types = [\"credit-card\"]", "account_types = [\"loan\", \"loan\"]"),
            ("credentials = \"password\"", "credentials = \"pin\""),
            ("tested = \"2026-12-01\"", "tested = \"2026-13-01\""),
            ("min_kontofux = \"0.0.8\"", "min_kontofux = \"next\""),
            ("key = \"user\"", "key = \"User\""),
        ] {
            assert!(website_with(replace, with).is_err(), "{with}");
        }
        assert!(website_with(CODE, &CODE.to_uppercase()).is_err());
        assert!(website_with(CODE, &CODE[1..]).is_err());
    }
}
