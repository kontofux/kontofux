/* plugins.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugins the user allowed, as the encrypted database keeps them: the
//! main switch, one approval per plugin id, and the developers' keys the
//! user trusts. Part of the on-disk format, like everything in
//! `crate::model`. What a plugin bundle is and when one is approved is
//! decided by the app (`kontofux-app`); this module keeps the rules that
//! protect the stored data:
//!
//! - **One signer per plugin id.** A plugin of an approved id signed by
//!   another key is never approved beside it ([`ApprovalError::OtherSigner`]):
//!   the approved one must be forgotten first ([`Database::forget_plugin`]),
//!   which removes the stored states and secrets of its connections. So the
//!   states under its backend (`plugin-<id>`) are only ever the one approved
//!   signer's.
//! - **The highest approved version is never lowered**, so an older bundle
//!   is never taken for an update.
//! - Nothing here starts or reaches a plugin; turning plugins off removes
//!   nothing.

use serde::{Deserialize, Serialize};

use crate::{AccountType, Database, PinStorage};
use kontofux_model::{PluginCredentials, PluginId, PluginKind, PluginVersion, SignerId};

/// The plugins the user allowed. All off in a new database and in one
/// converted from an older version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRegistry {
    /// "Allow Plugins": off, no plugin is started.
    pub(crate) allowed: bool,
    /// At most one per plugin id (see the module documentation).
    pub(crate) approvals: Vec<PluginApproval>,
    /// Developers' keys the user trusts beside the one built into Kontofux.
    pub(crate) trusted_keys: Vec<TrustedKey>,
}

/// The user's approval of one plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginApproval {
    pub plugin: PluginId,
    pub signer: SignerId,
    /// The plugin's own switch.
    pub enabled: bool,
    /// The SHA-256 of the approved bundle's signed manifest (which names its
    /// code's hash): a bundle with another one is not this approval's.
    pub bundle_hash: [u8; 32],
    /// What the approved version may do; one that asks for more needs the
    /// user again.
    pub permissions: PluginPermissions,
    /// The highest version the user approved, also when they went back to
    /// an older one since.
    pub highest_version: PluginVersion,
}

/// What an approved plugin may do, as its manifest asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissions {
    pub kind: PluginKind,
    /// The hosts it may reach (exact names, port 443).
    pub hosts: Vec<String>,
    /// The hosts the sign-in window may show for it.
    pub login_hosts: Vec<String>,
    /// Its ways to sign in through the sign-in window.
    pub logins: Vec<LoginPermission>,
    /// The pages it may ask Kontofux to open.
    pub links: PluginLinks,
    /// The kinds of account it reads.
    pub account_types: Vec<AccountType>,
    /// The secret its connections keep.
    pub credentials: PluginCredentials,
}

/// One way of a website plugin to sign in: where the sign-in window starts
/// and the page that says the user is signed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginPermission {
    /// The login's id in the manifest.
    pub id: String,
    /// The https address the window opens.
    pub start: String,
    /// The address prefix that means the sign-in succeeded.
    pub success: String,
}

/// The pages of a provider a plugin may have Kontofux open (after the user
/// clicked).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLinks {
    /// Where the user renews their consent.
    pub renew: Option<String>,
    /// Where the user revokes it.
    pub revoke: Option<String>,
    pub help: Option<String>,
}

/// A developer's key the user trusts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedKey {
    pub signer: SignerId,
    /// The user's name for it.
    pub name: String,
}

/// Why an approval wasn't recorded. Nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalError {
    /// The plugin id is approved for another signer: that approval must be
    /// forgotten first.
    OtherSigner,
}

impl std::fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ApprovalError::OtherSigner => "the plugin is approved with another signer",
        })
    }
}

impl std::error::Error for ApprovalError {}

impl PluginRegistry {
    /// Whether "Allow Plugins" is on.
    pub fn allowed(&self) -> bool {
        self.allowed
    }

    /// Every approval, in the order they were first given.
    pub fn approvals(&self) -> &[PluginApproval] {
        &self.approvals
    }

    /// The approval of `plugin`. `None` also if a damaged file holds more
    /// than one: then none of them counts.
    pub fn approval(&self, plugin: &PluginId) -> Option<&PluginApproval> {
        let mut found = self.approvals.iter().filter(|approval| approval.plugin == *plugin);
        match (found.next(), found.next()) {
            (Some(approval), None) => Some(approval),
            _ => None,
        }
    }

    pub fn trusted_keys(&self) -> &[TrustedKey] {
        &self.trusted_keys
    }

    /// Whether the user trusts `signer`'s key (the built-in one is the
    /// app's to know).
    pub fn trusts(&self, signer: &SignerId) -> bool {
        self.trusted_keys.iter().any(|key| key.signer == *signer)
    }
}

impl Database {
    /// The plugins the user allowed.
    pub fn plugins(&self) -> &PluginRegistry {
        &self.plugins
    }

    /// Turns "Allow Plugins" on or off. Off removes nothing: approvals,
    /// connections and their data stay.
    pub fn set_plugins_allowed(&mut self, allowed: bool) {
        self.plugins.allowed = allowed;
    }

    /// Records the user's approval of a plugin: a new one, or one that
    /// replaces the approval of the same plugin and signer. The stored
    /// highest version stays if it is higher than `approval`'s.
    ///
    /// # Errors
    ///
    /// [`ApprovalError::OtherSigner`] if the plugin id is approved for
    /// another signer.
    pub fn record_plugin_approval(&mut self, mut approval: PluginApproval) -> Result<(), ApprovalError> {
        let plugin = approval.plugin.clone();
        let stored = || self.plugins.approvals.iter().filter(|stored| stored.plugin == plugin);
        if stored().any(|stored| stored.signer != approval.signer) {
            return Err(ApprovalError::OtherSigner);
        }
        if let Some(highest) = stored().map(|stored| stored.highest_version).max() {
            approval.highest_version = approval.highest_version.max(highest);
        }
        match self.plugins.approvals.iter().position(|stored| stored.plugin == plugin) {
            Some(index) => {
                self.plugins.approvals[index] = approval;
                // Keeps its place; a damaged file's second one goes.
                let mut first = true;
                self.plugins.approvals.retain(|stored| stored.plugin != plugin || std::mem::take(&mut first));
            }
            None => self.plugins.approvals.push(approval),
        }
        Ok(())
    }

    /// Switches the approved plugin `plugin` on or off; off removes
    /// nothing. Returns whether it is approved.
    pub fn set_plugin_enabled(&mut self, plugin: &PluginId, enabled: bool) -> bool {
        let mut found = false;
        for approval in self.plugins.approvals.iter_mut().filter(|approval| approval.plugin == *plugin) {
            approval.enabled = enabled;
            found = true;
        }
        found
    }

    /// Forgets the approval of `plugin` and what its connections keep for
    /// it: their stored states and remembered secrets, also where there is
    /// no approval (any more). The connections, their accounts and
    /// transactions stay; they need to be set up again. Returns the approval
    /// it forgot, if there was one.
    pub fn forget_plugin(&mut self, plugin: &PluginId) -> Option<PluginApproval> {
        let forgotten = self
            .plugins
            .approvals
            .iter()
            .position(|approval| approval.plugin == *plugin)
            .map(|index| self.plugins.approvals.remove(index));
        // A damaged file's second approval of the id goes too.
        self.plugins.approvals.retain(|approval| approval.plugin != *plugin);
        let backend = plugin.backend_id();
        self.backend_states.retain(|state| state.backend != backend);
        for connection in self.bank_connections.iter_mut() {
            let of_plugin = connection.kind.plugin().is_some_and(|login| login.plugin == *plugin);
            if of_plugin || connection.backend == backend {
                connection.pin = PinStorage::Off;
            }
        }
        forgotten
    }

    /// Trusts the developer's key `key.signer` under `key.name`, or renames
    /// it if it is trusted already.
    pub fn trust_signer(&mut self, key: TrustedKey) {
        match self.plugins.trusted_keys.iter_mut().find(|trusted| trusted.signer == key.signer) {
            Some(trusted) => trusted.name = key.name,
            None => self.plugins.trusted_keys.push(key),
        }
    }

    /// No longer trusts `signer`'s key. Approvals of its plugins stay (the
    /// app no longer starts them while it isn't trusted). Returns whether
    /// it was trusted.
    pub fn distrust_signer(&mut self, signer: &SignerId) -> bool {
        let before = self.plugins.trusted_keys.len();
        self.plugins.trusted_keys.retain(|key| key.signer != *signer);
        self.plugins.trusted_keys.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BackendState, BankConnection, BankExtras, ConnectionKind, LoginSecret, Timestamp};
    use kontofux_model::{PluginLogin, PluginSettings};

    fn id(text: &str) -> PluginId {
        PluginId::new(text).unwrap()
    }

    fn signer(byte: u8) -> SignerId {
        SignerId::from_bytes([byte; 32])
    }

    fn version(major: u32, minor: u32) -> PluginVersion {
        PluginVersion { major, minor, patch: 0 }
    }

    fn approval(plugin: &str, by: u8, highest: PluginVersion) -> PluginApproval {
        PluginApproval {
            plugin: id(plugin),
            signer: signer(by),
            enabled: true,
            bundle_hash: [by; 32],
            permissions: PluginPermissions {
                kind: PluginKind::Website,
                hosts: vec!["www.example.com".to_string()],
                login_hosts: vec![],
                logins: vec![],
                links: PluginLinks::default(),
                account_types: vec![AccountType::CreditCard],
                credentials: PluginCredentials::Password,
            },
            highest_version: highest,
        }
    }

    fn plugin_connection(id_: u64, plugin: &str, by: u8, login: &str) -> BankConnection {
        BankConnection {
            id: id_,
            name: "Card".to_string(),
            kind: ConnectionKind::Plugin(PluginLogin {
                plugin: id(plugin),
                signer: signer(by),
                settings: PluginSettings::default(),
            }),
            backend: id(plugin).backend_id(),
            backend_ref: Some(login.to_string()),
            last_sync: None,
            pin: PinStorage::Stored(LoginSecret::new("secret".to_string()).unwrap()),
            tracked_orders: vec![],
            settled_orders: vec![],
            extras: BankExtras::default(),
        }
    }

    fn state(backend: &str, login: &str) -> BackendState {
        BackendState {
            backend: crate::BackendId::new(backend).unwrap(),
            login: login.to_string(),
            format: 1,
            data: vec![1],
            captured_at: Timestamp(0),
        }
    }

    #[test]
    fn plugins_start_off_with_nothing_approved() {
        let database = Database::empty();
        assert!(!database.plugins().allowed());
        assert!(database.plugins().approvals().is_empty() && database.plugins().trusted_keys().is_empty());
    }

    #[test]
    fn the_main_switch_removes_nothing() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(1, 0))).unwrap();
        database.set_plugins_allowed(true);
        assert!(database.plugins().allowed());
        database.set_plugins_allowed(false);
        assert!(!database.plugins().allowed());
        assert!(database.plugins().approval(&id("amex-de")).is_some());
    }

    /// A stranger's plugin with an approved id never gets an approval
    /// beside the approved one.
    #[test]
    fn a_plugin_id_is_approved_for_one_signer_only() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(1, 0))).unwrap();
        let before = database.plugins().clone();

        assert_eq!(
            database.record_plugin_approval(approval("amex-de", 2, version(9, 0))),
            Err(ApprovalError::OtherSigner)
        );

        assert_eq!(*database.plugins(), before);
        assert!(database.record_plugin_approval(approval("other", 2, version(1, 0))).is_ok());
        assert_eq!(database.plugins().approvals().len(), 2);
    }

    #[test]
    fn the_highest_approved_version_is_never_lowered() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(2, 1))).unwrap();
        let mut older = approval("amex-de", 1, version(1, 9));
        older.bundle_hash = [9; 32];
        database.record_plugin_approval(older).unwrap();
        let stored = database.plugins().approval(&id("amex-de")).unwrap();
        assert_eq!(stored.highest_version, version(2, 1));
        assert_eq!(stored.bundle_hash, [9; 32], "the approved bundle is the older one");

        database.record_plugin_approval(approval("amex-de", 1, version(2, 10))).unwrap();
        assert_eq!(database.plugins().approval(&id("amex-de")).unwrap().highest_version, version(2, 10));
        assert_eq!(database.plugins().approvals().len(), 1);
    }

    #[test]
    fn two_approvals_of_one_id_count_as_none() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(1, 0))).unwrap();
        // Only a damaged or hand-made file holds this.
        database.plugins.approvals.push(approval("amex-de", 2, version(1, 0)));
        assert_eq!(database.plugins().approval(&id("amex-de")), None);
        assert_eq!(
            database.record_plugin_approval(approval("amex-de", 1, version(1, 1))),
            Err(ApprovalError::OtherSigner)
        );
        assert!(database.forget_plugin(&id("amex-de")).is_some());
        assert!(database.plugins().approvals().is_empty());
    }

    #[test]
    fn a_plugin_is_switched_off_without_losing_its_approval() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(1, 0))).unwrap();
        assert!(database.set_plugin_enabled(&id("amex-de"), false));
        assert!(!database.plugins().approval(&id("amex-de")).unwrap().enabled);
        assert!(!database.set_plugin_enabled(&id("unknown"), true));
    }

    /// Forgetting a plugin takes what its connections keep for it, and
    /// nothing of any other connection; then another signer may be
    /// approved.
    #[test]
    fn forgetting_a_plugin_removes_its_states_and_secrets_only() {
        let mut database = Database::empty();
        database.record_plugin_approval(approval("amex-de", 1, version(1, 0))).unwrap();
        database.record_plugin_approval(approval("other", 1, version(1, 0))).unwrap();
        database.bank_connections.push(plugin_connection(1, "amex-de", 1, "p1.a"));
        database.bank_connections.push(plugin_connection(2, "other", 1, "p1.b"));
        database.backend_states.push(state("plugin-amex-de", "p1.a"));
        database.backend_states.push(state("plugin-other", "p1.b"));
        database.backend_states.push(state("kontofux-fints", "p1.a"));

        let forgotten = database.forget_plugin(&id("amex-de")).unwrap();

        assert_eq!(forgotten.signer, signer(1));
        assert_eq!(database.plugins().approval(&id("amex-de")), None);
        let backends: Vec<&str> = database.backend_states.iter().map(|state| state.backend.as_str()).collect();
        assert_eq!(backends, ["plugin-other", "kontofux-fints"]);
        assert_eq!(database.bank_connections[0].pin, PinStorage::Off);
        assert!(matches!(database.bank_connections[1].pin, PinStorage::Stored(_)));
        assert_eq!(database.bank_connections.len(), 2, "the connections stay");
        assert!(database.record_plugin_approval(approval("amex-de", 2, version(1, 0))).is_ok());
        assert_eq!(database.forget_plugin(&id("unknown")), None);
    }

    /// What a plugin's connections keep goes even when the plugin was never
    /// approved here, or its approval is gone already.
    #[test]
    fn forgetting_a_plugin_without_an_approval_still_removes_its_states_and_secrets() {
        let mut database = Database::empty();
        database.bank_connections.push(plugin_connection(1, "amex-de", 1, "p1.a"));
        database.backend_states.push(state("plugin-amex-de", "p1.a"));
        database.backend_states.push(state("plugin-other", "p1.b"));

        assert_eq!(database.forget_plugin(&id("amex-de")), None);

        let backends: Vec<&str> = database.backend_states.iter().map(|state| state.backend.as_str()).collect();
        assert_eq!(backends, ["plugin-other"]);
        assert_eq!(database.bank_connections[0].pin, PinStorage::Off);
    }

    #[test]
    fn trusted_keys_are_kept_once_each() {
        let mut database = Database::empty();
        database.trust_signer(TrustedKey { signer: signer(3), name: "Erika".to_string() });
        database.trust_signer(TrustedKey { signer: signer(3), name: "Erika M.".to_string() });
        assert!(database.plugins().trusts(&signer(3)));
        assert_eq!(database.plugins().trusted_keys().len(), 1);
        assert_eq!(database.plugins().trusted_keys()[0].name, "Erika M.");
        assert!(database.distrust_signer(&signer(3)));
        assert!(!database.distrust_signer(&signer(3)));
        assert!(!database.plugins().trusts(&signer(3)));
    }
}
