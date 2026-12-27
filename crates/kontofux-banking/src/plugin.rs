/* plugin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the app tells a plugin host about the plugin it is to run
//! ([`ClientMessage::LoadPlugin`](crate::protocol::ClientMessage::LoadPlugin)),
//! and what the host confirms in its `Ready`.
//!
//! The app sends only a plugin it verified and the user approved: its
//! code, whose hash it checked right before, and what the approval grants
//! ([`PluginGrant`]), taken from the approval, never from the bundle or the
//! plugin. The host holds the plugin to the grant (the hosts it may reach,
//! the secret it may ask for) whatever the plugin's code tries; the app
//! checks the same rules on its side.

use kontofux_model::{PluginCredentials, PluginId, PluginKind, PluginVersion, SignerId};
use serde::{Deserialize, Serialize};

use crate::validate::{self, ensure, Validate};

/// The newest version of the plugin interface this build runs: the WIT
/// world `kontofux:plugin@1.0.0`. Its plugin host runs every released world
/// of the same major version up to this minor (docs/plugins.md,
/// "Compatibility").
pub const PLUGIN_API: PluginApi = PluginApi { major: 1, minor: 0 };

/// The largest plugin code (a WebAssembly component) a host loads.
pub const MAX_PLUGIN_CODE_LEN: usize = 32 << 20;

/// The most hosts a plugin may declare.
pub const MAX_PLUGIN_HOSTS: usize = 32;

/// The most sign-in ways (`logins`) a plugin may declare.
pub const MAX_PLUGIN_LOGINS: usize = 8;

/// A version of the plugin interface: the WIT world
/// `kontofux:plugin@<major>.<minor>.0`, as a manifest's `api` names it
/// (`"<major>.<minor>"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PluginApi {
    pub major: u16,
    pub minor: u16,
}

/// Whether this build runs plugins of a version of the plugin interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiSupport {
    /// It does: a released world of [`PLUGIN_API`]'s major version, at most
    /// its minor.
    Runs,
    /// A later world than this build knows: a newer Kontofux runs it.
    NeedsNewerKontofux,
    /// A world before 1.0 (never released: the interface's test versions)
    /// or of an earlier major version this build no longer runs.
    NoLonger,
}

impl PluginApi {
    /// The version written `major.minor` (decimal, no leading zeros, no
    /// sign); anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let number = |part: &str| {
            let plain =
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
            plain.then(|| part.parse::<u16>().ok()).flatten()
        };
        let (major, minor) = text.split_once('.')?;
        Some(Self { major: number(major)?, minor: number(minor)? })
    }

    /// Whether this build runs plugins built for `self`.
    pub fn support(self) -> ApiSupport {
        if self.major == 0 || self.major < PLUGIN_API.major {
            ApiSupport::NoLonger
        } else if self.major > PLUGIN_API.major || self.minor > PLUGIN_API.minor {
            ApiSupport::NeedsNewerKontofux
        } else {
            ApiSupport::Runs
        }
    }
}

impl std::fmt::Display for PluginApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A page of the provider a plugin may have Kontofux open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PluginLink {
    /// Where the user renews their consent.
    Renew,
    /// Where the user revokes it.
    Revoke,
    Help,
}

/// What the user's approval lets the plugin do, as far as its host
/// enforces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginGrant {
    pub kind: PluginKind,
    /// The only hosts its requests may go to (exact names, HTTPS on 443).
    pub hosts: Vec<String>,
    /// The secret its connections keep, the only one it may ask for.
    pub credentials: PluginCredentials,
    /// The ids of its ways to sign in through the sign-in window.
    pub logins: Vec<String>,
    /// The pages of its provider it may ask to open.
    pub links: Vec<PluginLink>,
}

/// The plugin a plugin host is to run: who it is, what it may do, and its
/// code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCode {
    pub plugin: PluginId,
    pub signer: SignerId,
    pub version: PluginVersion,
    /// The plugin interface its manifest says the code is built for; the
    /// host runs the code only if it is exactly that world's.
    pub api: PluginApi,
    pub grant: PluginGrant,
    /// The WebAssembly component, as the approved bundle holds it.
    pub code: Vec<u8>,
}

impl PluginCode {
    /// What a host that loaded it confirms.
    pub fn loaded(&self) -> LoadedPlugin {
        LoadedPlugin { plugin: self.plugin.clone(), signer: self.signer, version: self.version, api: self.api }
    }
}

/// What a plugin host runs, as its `Ready` names it: the client checks it
/// is exactly the plugin it sent, on the interface its manifest names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedPlugin {
    pub plugin: PluginId,
    pub signer: SignerId,
    pub version: PluginVersion,
    pub api: PluginApi,
}

/// What a plugin's prompt asks for, for its [`PromptBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptClass {
    /// Its secret: a password or a credential bundle.
    Secret,
    /// A one-time code.
    Code,
    /// An approval in the provider's app.
    Approval,
    /// Opening one of its declared pages.
    Link,
    /// The sign-in window.
    SignIn,
}

impl PromptClass {
    /// The class of a protocol prompt; `None` for one no plugin may ask
    /// (the payee warning).
    pub fn of(prompt: &crate::Prompt) -> Option<Self> {
        match prompt {
            crate::Prompt::Secret(_) | crate::Prompt::Credential(_) => Some(PromptClass::Secret),
            crate::Prompt::Tan(_) => Some(PromptClass::Code),
            crate::Prompt::Decoupled(_) => Some(PromptClass::Approval),
            crate::Prompt::OpenLink(_) => Some(PromptClass::Link),
            crate::Prompt::SignIn(_) => Some(PromptClass::SignIn),
            crate::Prompt::PayeeVerification(_) => None,
        }
    }
}

/// How many prompts one operation of a plugin may ask: at most 3 secret
/// asks, 5 codes, 3 approvals, 3 opened links, 1 sign-in window and 12 in
/// all. Both the app and the plugin host count, each on its own; beyond
/// that the operation ends as a protocol violation, so a plugin can't
/// pester the user (or phish by repetition).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptBudget {
    asked: [u8; 5],
    total: u8,
}

impl PromptBudget {
    /// The most prompts of each class, in the order of [`PromptClass`].
    pub const LIMITS: [u8; 5] = [3, 5, 3, 3, 1];
    /// The most prompts in all.
    pub const TOTAL: u8 = 12;

    /// Counts a prompt of `class`; `false` (and nothing counted) if it is
    /// one too many.
    pub fn admit(&mut self, class: PromptClass) -> bool {
        let index = class as usize;
        if self.asked[index] >= Self::LIMITS[index] || self.total >= Self::TOTAL {
            return false;
        }
        self.asked[index] += 1;
        self.total += 1;
        true
    }
}

/// Whether `name` is a host name a plugin may declare: lowercase ASCII
/// letters, digits and `-` in dot-separated labels of 1 to 63 bytes, none
/// starting or ending with `-`, at least two labels, at most 253 bytes in
/// all, and not all digits in the last label (so never an IPv4 literal; an
/// IPv6 literal has no valid label at all). No wildcards, no trailing dot.
pub fn is_plugin_host_name(name: &str) -> bool {
    let labels: Vec<&str> = name.split('.').collect();
    let label_ok = |label: &&str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    name.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(label_ok)
        && labels.last().is_some_and(|last| !last.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `id` is a valid id of a plugin's sign-in way: like a plugin id,
/// `[a-z][a-z0-9-]{0,23}`.
pub fn is_login_id(id: &str) -> bool {
    PluginId::new(id).is_ok()
}

impl Validate for PluginGrant {
    fn validate(&self) -> validate::Result {
        ensure(self.hosts.len() <= MAX_PLUGIN_HOSTS, "plugin.hosts", "too many")?;
        ensure(self.hosts.iter().all(|host| is_plugin_host_name(host)), "plugin.hosts", "not a host name")?;
        ensure(self.logins.len() <= MAX_PLUGIN_LOGINS, "plugin.logins", "too many")?;
        ensure(self.logins.iter().all(|id| is_login_id(id)), "plugin.logins", "not a login id")?;
        ensure(self.links.windows(2).all(|pair| pair[0] < pair[1]), "plugin.links", "not sorted or repeated")?;
        // The kinds' rules (as the app's manifest check has them): a website
        // signs in only through the sign-in window and keeps no secret a
        // plugin gets; an aggregator has no sign-in window.
        match self.kind {
            PluginKind::Website => {
                ensure(!self.logins.is_empty(), "plugin.logins", "a website plugin needs one")?;
                ensure(
                    self.credentials != PluginCredentials::CredentialBundle,
                    "plugin.credentials",
                    "a website plugin keeps no credential bundle",
                )
            }
            PluginKind::Aggregator => ensure(self.logins.is_empty(), "plugin.logins", "for a website plugin only"),
        }
    }
}

impl Validate for PluginCode {
    fn validate(&self) -> validate::Result {
        ensure(!self.code.is_empty(), "plugin.code", "empty")?;
        ensure(self.code.len() <= MAX_PLUGIN_CODE_LEN, "plugin.code", "too large")?;
        ensure(self.api.support() == ApiSupport::Runs, "plugin.api", "an interface this build doesn't run")?;
        self.grant.validate()
    }
}

impl Validate for LoadedPlugin {
    fn validate(&self) -> validate::Result {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> PluginGrant {
        PluginGrant {
            kind: PluginKind::Aggregator,
            hosts: vec!["api.example.com".into()],
            credentials: PluginCredentials::CredentialBundle,
            logins: vec![],
            links: vec![PluginLink::Renew, PluginLink::Revoke],
        }
    }

    #[test]
    fn host_names_are_exact_lowercase_dns_names() {
        for good in ["api.example.com", "a.b", "x-1.example.de", "xn--mnchen-3ya.de", &format!("{}.de", "a".repeat(63))]
        {
            assert!(is_plugin_host_name(good), "{good}");
        }
        for bad in [
            "",
            "localhost",
            "example.com.",
            ".example.com",
            "*.example.com",
            "API.example.com",
            "1.2.3.4",
            "127.0.0.1",
            "[::1]",
            "::1",
            "-a.example.com",
            "a-.example.com",
            "a..example.com",
            "example.com:443",
            "exa mple.com",
            "exämple.com",
            &format!("{}.de", "a".repeat(64)),
            &format!("{}.de", "a.".repeat(126)),
        ] {
            assert!(!is_plugin_host_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_grant_follows_the_kind_rules() {
        assert!(grant().validate().is_ok());
        let website = PluginGrant {
            kind: PluginKind::Website,
            credentials: PluginCredentials::Password,
            logins: vec!["main".into()],
            ..grant()
        };
        assert!(website.validate().is_ok());
        let no_login = PluginGrant { logins: vec![], ..website.clone() };
        assert!(no_login.validate().is_err());
        let website_bundle = PluginGrant { credentials: PluginCredentials::CredentialBundle, ..website };
        assert!(website_bundle.validate().is_err());
        let aggregator_login = PluginGrant { logins: vec!["main".into()], ..grant() };
        assert!(aggregator_login.validate().is_err());
    }

    #[test]
    fn a_grant_is_bounded() {
        let ip = PluginGrant { hosts: vec!["10.0.0.1".into()], ..grant() };
        assert!(ip.validate().is_err());
        let many = PluginGrant { hosts: vec!["a.example.com".into(); MAX_PLUGIN_HOSTS + 1], ..grant() };
        assert!(many.validate().is_err());
        let repeated = PluginGrant { links: vec![PluginLink::Renew, PluginLink::Renew], ..grant() };
        assert!(repeated.validate().is_err());
        let unsorted = PluginGrant { links: vec![PluginLink::Help, PluginLink::Renew], ..grant() };
        assert!(unsorted.validate().is_err());
    }

    #[test]
    fn prompts_are_bounded_per_class_and_in_all() {
        let classes =
            [PromptClass::Secret, PromptClass::Code, PromptClass::Approval, PromptClass::Link, PromptClass::SignIn];
        for (class, limit) in classes.iter().zip(PromptBudget::LIMITS) {
            let mut budget = PromptBudget::default();
            for _ in 0..limit {
                assert!(budget.admit(*class), "{class:?}");
            }
            assert!(!budget.admit(*class), "{class:?} beyond {limit}");
            assert!(budget.admit(PromptClass::Code) || *class == PromptClass::Code, "others still go");
        }
        let mut budget = PromptBudget::default();
        let mixed = [PromptClass::Secret; 3]
            .into_iter()
            .chain([PromptClass::Code; 5])
            .chain([PromptClass::Approval; 3])
            .chain([PromptClass::SignIn]);
        for class in mixed {
            assert!(budget.admit(class));
        }
        assert!(!budget.admit(PromptClass::Link), "12 in all");
    }

    #[test]
    fn code_is_bounded() {
        let code = |len| PluginCode {
            plugin: PluginId::new("demo").unwrap(),
            signer: SignerId::from_bytes([3; 32]),
            version: PluginVersion { major: 1, minor: 0, patch: 0 },
            api: PLUGIN_API,
            grant: grant(),
            code: vec![0; len],
        };
        assert!(code(1).validate().is_ok());
        assert!(code(MAX_PLUGIN_CODE_LEN).validate().is_ok());
        assert!(code(0).validate().is_err());
        assert!(code(MAX_PLUGIN_CODE_LEN + 1).validate().is_err());
        assert_eq!(code(1).loaded().api, PLUGIN_API);
        for api in
            [PluginApi { major: 0, minor: 1 }, PluginApi { major: 1, minor: 1 }, PluginApi { major: 2, minor: 0 }]
        {
            assert!(PluginCode { api, ..code(1) }.validate().is_err(), "{api}");
        }
    }

    #[test]
    fn an_api_is_major_dot_minor() {
        assert_eq!(PluginApi::parse("1.0"), Some(PluginApi { major: 1, minor: 0 }));
        assert_eq!(PluginApi::parse("12.34"), Some(PluginApi { major: 12, minor: 34 }));
        assert_eq!(PluginApi::parse("0.1"), Some(PluginApi { major: 0, minor: 1 }));
        for bad in
            ["", "1", "1.", ".0", "1.0.0", "01.0", "1.00", "+1.0", "-1.0", "1.0 ", " 1.0", "1,0", "65536.0", "1.a"]
        {
            assert_eq!(PluginApi::parse(bad), None, "{bad:?}");
        }
        assert_eq!(PluginApi { major: 1, minor: 2 }.to_string(), "1.2");
    }

    /// Every minor of the newest major up to the newest runs; a later one,
    /// or a later major, needs a newer Kontofux; the test versions before
    /// 1.0 never run.
    #[test]
    fn this_build_runs_every_minor_of_its_major_up_to_its_own() {
        let api = |major, minor| PluginApi { major, minor };
        for minor in 0..=PLUGIN_API.minor {
            assert_eq!(api(PLUGIN_API.major, minor).support(), ApiSupport::Runs, "{minor}");
        }
        assert_eq!(api(PLUGIN_API.major, PLUGIN_API.minor + 1).support(), ApiSupport::NeedsNewerKontofux);
        assert_eq!(api(PLUGIN_API.major + 1, 0).support(), ApiSupport::NeedsNewerKontofux);
        assert_eq!(api(0, 1).support(), ApiSupport::NoLonger);
        assert_eq!(api(0, 0).support(), ApiSupport::NoLonger);
        assert_eq!(PLUGIN_API, api(1, 0), "the world released with Kontofux 0.0.8");
    }
}
