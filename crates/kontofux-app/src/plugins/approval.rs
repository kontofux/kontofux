/* approval.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! When a plugin bundle may run: the user's approval of it, and the rules
//! for its updates.
//!
//! - **One signer per plugin id.** A bundle of an approved id signed by
//!   another key is a [`ApprovalState::Conflict`] until the user forgets the
//!   approved one; bundles of different signers are never versions of each
//!   other.
//! - **One kind per plugin id.** A bundle of another kind (website,
//!   aggregator) is no update either ([`ApprovalState::KindChanged`]): it is
//!   a new plugin, approvable only once the approved one is forgotten and
//!   its connections set up again.
//! - **Exactly the approved bundle runs**: the approval holds the hash of
//!   its manifest, which names its code's hash.
//! - **An update is approved by itself only if it is strictly newer than
//!   every version the user approved, from the same signer, and asks for no
//!   permission the approved one didn't have** ([`ApprovalState::AutoUpdate`]).
//!   Anything else needs the user: new permissions are shown as what they
//!   add ([`PermissionChanges`]); an older version, or the same version with
//!   other content, is said to be one ([`ApprovalState::Older`],
//!   [`ApprovalState::SameVersionChanged`]), and approving it never lowers
//!   the highest approved version, so no later bundle can roll back past it
//!   by itself.

use kontofux_core::plugin::{PluginCredentials, PluginId, PluginKind, PluginVersion, SignerId};
use kontofux_core::{AccountType, ApprovalError, Database, LoginPermission, PluginApproval, PluginPermissions};

use super::catalog::VerifiedPlugin;
use super::signature::Trust;

/// Where a verified bundle stands with the user's approvals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalState {
    /// Its id isn't approved: the user may approve it, seeing its
    /// permissions.
    New,
    /// It is the approved bundle.
    Approved,
    /// A newer version from the same signer asking for nothing more:
    /// approved without asking ([`apply_auto_updates`]).
    AutoUpdate,
    /// A newer version from the same signer that asks for more: the user
    /// decides, seeing what it adds.
    NewPermissions(PermissionChanges),
    /// Older than the newest version the user approved: the user decides
    /// ("This is an older version than the one you approved").
    Older { highest: PluginVersion },
    /// The version the user approved last, with other content: the user
    /// decides.
    SameVersionChanged,
    /// The id is approved for another signer: shown as a conflict with it,
    /// and not approvable until that one is forgotten.
    Conflict { approved: SignerId },
    /// The id is approved as another kind of plugin: a new plugin, not
    /// approvable until the approved one is forgotten.
    KindChanged { approved: PluginKind },
}

/// What a bundle's permissions add to the approved ones: only additions
/// count, fewer permissions are no change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionChanges {
    pub hosts: Vec<String>,
    pub login_hosts: Vec<String>,
    /// Logins with a new id, start or success address.
    pub logins: Vec<LoginPermission>,
    /// Links that are new or point elsewhere.
    pub links: Vec<String>,
    pub account_types: Vec<AccountType>,
    /// It keeps another secret than before.
    pub credentials: Option<PluginCredentials>,
}

impl PermissionChanges {
    /// What `wanted` adds to `approved`.
    pub fn between(approved: &PluginPermissions, wanted: &PluginPermissions) -> Self {
        let added = |wanted: &[String], approved: &[String]| -> Vec<String> {
            wanted.iter().filter(|item| !approved.contains(item)).cloned().collect()
        };
        let links = [
            (&wanted.links.renew, &approved.links.renew),
            (&wanted.links.revoke, &approved.links.revoke),
            (&wanted.links.help, &approved.links.help),
        ]
        .into_iter()
        .filter_map(|(wanted, approved)| wanted.as_ref().filter(|link| Some(*link) != approved.as_ref()).cloned())
        .collect();
        let credentials = (wanted.credentials != approved.credentials && wanted.credentials != PluginCredentials::None)
            .then_some(wanted.credentials);
        PermissionChanges {
            hosts: added(&wanted.hosts, &approved.hosts),
            login_hosts: added(&wanted.login_hosts, &approved.login_hosts),
            logins: wanted.logins.iter().filter(|login| !approved.logins.contains(login)).cloned().collect(),
            links,
            account_types: wanted
                .account_types
                .iter()
                .filter(|account_type| !approved.account_types.contains(account_type))
                .copied()
                .collect(),
            credentials,
        }
    }

    /// Whether it adds nothing.
    pub fn is_empty(&self) -> bool {
        *self == PermissionChanges::default()
    }
}

/// Where `plugin` stands with the approvals in `database`.
pub fn approval_state(database: &Database, plugin: &VerifiedPlugin) -> ApprovalState {
    let registry = database.plugins();
    let id = &plugin.manifest.id;
    // (A damaged file's two approvals of one id count as none; the
    // database then refuses every new approval of the id.)
    let Some(approval) = registry.approval(id) else {
        return ApprovalState::New;
    };
    if approval.signer != plugin.signer.id() {
        return ApprovalState::Conflict { approved: approval.signer };
    }
    if approval.permissions.kind != plugin.manifest.permissions.kind {
        return ApprovalState::KindChanged { approved: approval.permissions.kind };
    }
    if approval.bundle_hash == plugin.manifest_hash {
        return ApprovalState::Approved;
    }
    let version = plugin.manifest.version;
    if version < approval.highest_version {
        return ApprovalState::Older { highest: approval.highest_version };
    }
    if version == approval.highest_version {
        return ApprovalState::SameVersionChanged;
    }
    let changes = PermissionChanges::between(&approval.permissions, &plugin.manifest.permissions);
    if changes.is_empty() {
        ApprovalState::AutoUpdate
    } else {
        ApprovalState::NewPermissions(changes)
    }
}

/// Why a plugin can't be approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproveError {
    /// Its id is approved for another signer: forget that one first.
    OtherSigner,
    /// Its id is approved as another kind of plugin: forget that one first.
    OtherKind,
    /// An unsigned bundle outside dev mode.
    Unsigned,
    /// Its signer is not trusted.
    Untrusted,
}

/// The approval of `plugin` (switched on or off as `enabled`).
fn approval_of(plugin: &VerifiedPlugin, enabled: bool) -> PluginApproval {
    PluginApproval {
        plugin: plugin.manifest.id.clone(),
        signer: plugin.signer.id(),
        enabled,
        bundle_hash: plugin.manifest_hash,
        permissions: plugin.manifest.permissions.clone(),
        highest_version: plugin.manifest.version,
    }
}

/// Records the user's approval of `plugin` in `database` (switched on);
/// an update of an approved one keeps its switch. The highest approved
/// version is never lowered (by the database's own rule).
pub fn approve(database: &mut Database, plugin: &VerifiedPlugin, dev_mode: bool) -> Result<(), ApproveError> {
    match plugin.trust {
        Trust::Project | Trust::Developer(_) => {}
        Trust::Unsigned if dev_mode => {}
        Trust::Unsigned => return Err(ApproveError::Unsigned),
        Trust::Untrusted => return Err(ApproveError::Untrusted),
    }
    let enabled = database.plugins().approval(&plugin.manifest.id).is_none_or(|approval| approval.enabled);
    database.record_plugin_approval(approval_of(plugin, enabled)).map_err(|error| match error {
        ApprovalError::OtherSigner => ApproveError::OtherSigner,
        ApprovalError::OtherKind => ApproveError::OtherKind,
    })
}

/// Approves the updates in `installed` that need no one's say
/// ([`ApprovalState::AutoUpdate`]): per plugin the newest such bundle. Says
/// which plugins were updated.
pub fn apply_auto_updates(database: &mut Database, installed: &[VerifiedPlugin], dev_mode: bool) -> Vec<PluginId> {
    let mut candidates: Vec<&VerifiedPlugin> =
        installed.iter().filter(|plugin| approval_state(database, plugin) == ApprovalState::AutoUpdate).collect();
    // Newest first: the first of each id is the one taken.
    candidates.sort_by_key(|plugin| std::cmp::Reverse(plugin.manifest.version));
    let mut updated: Vec<PluginId> = Vec::new();
    for plugin in candidates {
        if updated.contains(&plugin.manifest.id) {
            continue;
        }
        if approve(database, plugin, dev_mode).is_ok() {
            updated.push(plugin.manifest.id.clone());
        }
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::super::catalog::tests::verified;
    use super::super::signature::Signer;
    use super::*;
    use kontofux_core::PluginLinks;

    fn signer(byte: u8) -> Signer {
        Signer::Key { signer: SignerId::from_bytes([byte; 32]), key_id: [byte; 8] }
    }

    fn version(text: &str) -> PluginVersion {
        PluginVersion::parse(text).unwrap()
    }

    fn approved(database: &mut Database, plugin: &VerifiedPlugin) {
        approve(database, plugin, false).unwrap();
    }

    /// The same id from another signer, with the same version or a higher
    /// one, is a conflict: never approved beside the approved one.
    #[test]
    fn a_second_signer_with_the_same_id_is_a_conflict() {
        let mut database = Database::empty();
        let first = verified("example-card", "1.0.0", signer(1), Trust::Project);
        approved(&mut database, &first);
        for other_version in ["1.0.0", "9.0.0", "0.1.0"] {
            let other = verified("example-card", other_version, signer(2), Trust::Developer("Erika".into()));
            assert_eq!(approval_state(&database, &other), ApprovalState::Conflict { approved: first.signer.id() });
            assert_eq!(approve(&mut database, &other, false), Err(ApproveError::OtherSigner));
        }
        assert_eq!(
            apply_auto_updates(&mut database, &[verified("example-card", "2.0.0", signer(2), Trust::Project)], false),
            []
        );
        assert_eq!(database.plugins().approval(&first.manifest.id).unwrap().signer, first.signer.id());

        // Forgetting the approved one frees the id for the other.
        database.forget_plugin(&first.manifest.id);
        let other = verified("example-card", "1.0.0", signer(2), Trust::Project);
        assert_eq!(approval_state(&database, &other), ApprovalState::New);
        approved(&mut database, &other);
    }

    /// A plugin that changes its kind is a new plugin: never an update, not
    /// even a newer one with the same signer, until the approved one is
    /// forgotten.
    #[test]
    fn a_change_of_kind_is_never_an_update() {
        let mut database = Database::empty();
        let website = verified("example-card", "1.0.0", signer(1), Trust::Project);
        approved(&mut database, &website);
        let mut aggregator = verified("example-card", "2.0.0", signer(1), Trust::Project);
        aggregator.manifest.permissions.kind = PluginKind::Aggregator;
        aggregator.manifest.permissions.logins.clear();
        aggregator.manifest.permissions.login_hosts.clear();

        assert_eq!(
            approval_state(&database, &aggregator),
            ApprovalState::KindChanged { approved: PluginKind::Website }
        );
        assert_eq!(apply_auto_updates(&mut database, std::slice::from_ref(&aggregator), false), []);
        assert_eq!(approve(&mut database, &aggregator, false), Err(ApproveError::OtherKind));
        assert_eq!(database.plugins().approval(&website.manifest.id).unwrap().bundle_hash, website.manifest_hash);

        database.forget_plugin(&website.manifest.id);
        assert_eq!(approval_state(&database, &aggregator), ApprovalState::New);
    }

    #[test]
    fn the_approved_bundle_is_approved_and_nothing_else() {
        let mut database = Database::empty();
        let plugin = verified("example-card", "1.0.0", signer(1), Trust::Project);
        assert_eq!(approval_state(&database, &plugin), ApprovalState::New);
        approved(&mut database, &plugin);
        assert_eq!(approval_state(&database, &plugin), ApprovalState::Approved);
    }

    /// A strictly newer version from the same signer asking for nothing
    /// more is approved by itself, and keeps the plugin's switch.
    #[test]
    fn a_newer_version_with_the_same_permissions_updates_by_itself() {
        let mut database = Database::empty();
        approved(&mut database, &verified("example-card", "1.0.0", signer(1), Trust::Project));
        database.set_plugin_enabled(&PluginId::new("example-card").unwrap(), false);
        let newer = verified("example-card", "1.0.1", signer(1), Trust::Project);
        let newest = verified("example-card", "1.1.0", signer(1), Trust::Project);
        assert_eq!(approval_state(&database, &newer), ApprovalState::AutoUpdate);

        let updated = apply_auto_updates(&mut database, &[newer, newest.clone()], false);

        assert_eq!(updated, std::slice::from_ref(&newest.manifest.id));
        let approval = database.plugins().approval(&newest.manifest.id).unwrap();
        assert_eq!((approval.bundle_hash, approval.highest_version), (newest.manifest_hash, version("1.1.0")));
        assert!(!approval.enabled, "an update doesn't switch it on");
        assert_eq!(approval_state(&database, &newest), ApprovalState::Approved);
    }

    /// Fewer permissions are no change; any addition needs the user, and
    /// is shown as what it adds.
    #[test]
    fn a_newer_version_asking_for_more_needs_the_user() {
        let mut database = Database::empty();
        approved(&mut database, &verified("example-card", "1.0.0", signer(1), Trust::Project));
        let mut update = verified("example-card", "1.1.0", signer(1), Trust::Project);
        update.manifest.permissions.hosts.push("tracker.example.net".into());
        update.manifest_hash[0] ^= 1;
        let ApprovalState::NewPermissions(changes) = approval_state(&database, &update) else { panic!() };
        assert_eq!(changes.hosts, ["tracker.example.net"]);
        assert_eq!(apply_auto_updates(&mut database, &[update.clone()], false), []);

        let mut fewer = verified("example-card", "1.2.0", signer(1), Trust::Project);
        fewer.manifest.permissions.links = PluginLinks::default();
        fewer.manifest_hash[1] ^= 1;
        assert_eq!(approval_state(&database, &fewer), ApprovalState::AutoUpdate);

        approved(&mut database, &update);
        assert_eq!(approval_state(&database, &update), ApprovalState::Approved);
    }

    #[test]
    fn every_kind_of_permission_counts() {
        let base = verified("x", "1.0.0", signer(1), Trust::Project).manifest.permissions;
        let changed = |change: fn(&mut PluginPermissions)| {
            let mut wanted = base.clone();
            change(&mut wanted);
            PermissionChanges::between(&base, &wanted)
        };
        assert_eq!(changed(|p| p.login_hosts.push("captcha.example.net".into())).login_hosts, ["captcha.example.net"]);
        assert_eq!(changed(|p| p.logins[0].start = "https://login.example.com/other".into()).logins.len(), 1);
        assert_eq!(changed(|p| p.logins[0].success = "https://api.example.com/".into()).logins.len(), 1);
        assert_eq!(changed(|p| p.links.revoke = Some("https://www.example.com/revoke".into())).links.len(), 1);
        assert_eq!(changed(|p| p.links.help = Some("https://evil.example.net/".into())).links.len(), 1);
        assert_eq!(changed(|p| p.account_types.push(AccountType::Checking)).account_types, [AccountType::Checking]);
        let bundle = changed(|p| p.credentials = PluginCredentials::CredentialBundle);
        assert_eq!(bundle.credentials, Some(PluginCredentials::CredentialBundle));
        assert!(changed(|p| p.credentials = PluginCredentials::None).is_empty());
        assert!(changed(|p| p.hosts.clear()).is_empty());
        assert!(changed(|_| {}).is_empty());
    }

    /// No downgrade happens by itself, and approving one by hand keeps the
    /// highest approved version, so the next older bundle asks again.
    #[test]
    fn an_older_version_asks_and_never_lowers_the_highest() {
        let mut database = Database::empty();
        approved(&mut database, &verified("example-card", "2.0.0", signer(1), Trust::Project));
        let older = verified("example-card", "1.9.0", signer(1), Trust::Project);
        assert_eq!(approval_state(&database, &older), ApprovalState::Older { highest: version("2.0.0") });
        assert_eq!(apply_auto_updates(&mut database, std::slice::from_ref(&older), false), []);

        approved(&mut database, &older);
        let approval = database.plugins().approval(&older.manifest.id).unwrap();
        assert_eq!((approval.bundle_hash, approval.highest_version), (older.manifest_hash, version("2.0.0")));
        // 1.9.5 is newer than the running one but not than the highest approved.
        let between = verified("example-card", "1.9.5", signer(1), Trust::Project);
        assert_eq!(approval_state(&database, &between), ApprovalState::Older { highest: version("2.0.0") });
        let again = verified("example-card", "2.0.0", signer(1), Trust::Project);
        assert_eq!(approval_state(&database, &again), ApprovalState::SameVersionChanged);
        assert_eq!(
            approval_state(&database, &verified("example-card", "2.0.1", signer(1), Trust::Project)),
            ApprovalState::AutoUpdate
        );
    }

    /// The same version with other content is never taken for the
    /// approved one.
    #[test]
    fn the_same_version_with_another_hash_asks() {
        let mut database = Database::empty();
        let plugin = verified("example-card", "1.0.0", signer(1), Trust::Project);
        approved(&mut database, &plugin);
        let mut changed = plugin.clone();
        changed.manifest_hash[5] ^= 0x80;
        assert_eq!(approval_state(&database, &changed), ApprovalState::SameVersionChanged);
        assert_eq!(apply_auto_updates(&mut database, &[changed], false), []);
        assert_eq!(database.plugins().approval(&plugin.manifest.id).unwrap().bundle_hash, plugin.manifest_hash);
    }

    #[test]
    fn only_trusted_or_dev_mode_unsigned_bundles_are_approved() {
        let mut database = Database::empty();
        let stranger = verified("a", "1.0.0", signer(3), Trust::Untrusted);
        assert_eq!(approve(&mut database, &stranger, true), Err(ApproveError::Untrusted));
        let unsigned = verified("b", "1.0.0", Signer::Unsigned, Trust::Unsigned);
        assert_eq!(approve(&mut database, &unsigned, false), Err(ApproveError::Unsigned));
        assert!(database.plugins().approvals().is_empty());
        assert_eq!(approve(&mut database, &unsigned, true), Ok(()));
        let developer = verified("c", "1.0.0", signer(4), Trust::Developer("Erika".into()));
        assert_eq!(approve(&mut database, &developer, false), Ok(()));
    }
}
