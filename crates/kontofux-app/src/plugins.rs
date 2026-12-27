/* plugins.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Plugins on the app's side: their bundles, who signed them, their
//! manifests, the user's approvals, and the gate in front of every start
//! of a plugin (docs/architecture.md, "Plugins"; docs/threat-model.md).
//!
//! A plugin is identified by its id **and** its signer. Nothing bound to
//! one signer is ever handed to a bundle of another: the database approves
//! one signer per id, a bundle of another signer is a conflict until the
//! approved one is forgotten (which removes its connections' states and
//! secrets), and every connection names the signer it was set up with.
//!
//! - [`bundle`]: the `.kfxplugin` container, read bounded part by part.
//! - [`signature`]: the minisign signature, checked over the manifest's raw
//!   bytes before it is parsed; the signer (the SHA-256 of its key) and
//!   whether it is trusted.
//! - [`manifest`]: what the plugin is and may do, parsed only for a trusted
//!   signer (or, in dev mode, an unsigned bundle).
//! - [`catalog`]: the installed bundles, found on disk (file I/O: worker
//!   threads only).
//! - [`approval`]: the approval and update rules.
//! - [`gate`](mod@gate): whether a plugin may run for a request; fails closed before
//!   anything starts. A plugin that is switched off (or "Allow Plugins")
//!   is fully off: only its signature and manifest are read, to list it.
//!
//! - [`install`](mod@install): "Install from File…" and "Remove" of bundle
//!   files in the user's plugin directory.
//!
//! What the user changes in Preferences → Plugins goes through the functions
//! here, which keep these rules:
//! - Switching a plugin off ([`set_enabled`]) or "Allow Plugins"
//!   ([`set_allowed`]) stops a running operation of it at once: its host is
//!   killed, nothing more is sent to it.
//! - Forgetting a plugin ([`forget`]) and no longer trusting a developer's
//!   key ([`distrust`]) are refused while a bank operation runs (any, which
//!   covers the plugin's own), so nothing of the forgotten signer can be
//!   written back afterwards, and no plugin runs on trust taken back.
//! - Nothing here removes a connection, an account or a transaction: a
//!   plugin's connections stay readable whatever happens to the plugin.

pub mod approval;
pub mod bundle;
pub mod catalog;
pub mod dev_seed;
pub mod gate;
pub mod install;
pub mod manifest;
pub mod signature;
#[cfg(test)]
pub(crate) mod test_bundles;

pub use approval::{apply_auto_updates, approval_state, approve, ApprovalState, ApproveError, PermissionChanges};
pub use catalog::{discover, load_code, read_bundle, CodeError, Listed, Problem, ReadContext, VerifiedPlugin};
pub use gate::{
    create_login_request, gate, grant, link_address, new_login_ref, plugin_code, plugin_host_environment,
    prompt_permitted, still_approved, GateContext, PluginLaunch, PluginTarget,
};
pub use manifest::Manifest;
pub use signature::{fingerprint_text, key_id_text, Signer, Trust, TrustRoots};

use std::future::Future;
use std::path::PathBuf;

use kontofux_core::plugin::{PluginId, SignerId};
use kontofux_core::{PluginApproval, PluginRegistry, TrustedKey};

use crate::application::App;
use crate::bank_service::{BankFailure, BankService};
use crate::change::Change;
use install::{InstallError, Installed, RemoveError};

/// Why a plugin wasn't forgotten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgetError {
    /// A bank operation is running (it could be the plugin's, which would
    /// write its state back afterwards). Cancel it or let it end first.
    Running,
    /// The database is locked.
    Locked,
}

/// Forgets the plugin `plugin` (after the user confirmed): its approval
/// and its connections' stored states and secrets go; the connections, their
/// accounts and transactions stay and must be set up again. Not undoable,
/// and it ends every earlier undo point: nothing of the forgotten signer
/// comes back. Refused while any bank operation runs: stricter than
/// refusing only the plugin's own, and it covers every request of it
/// however it was started. Returns the approval it forgot, if there was
/// one.
pub fn forget(app: &App, service: &BankService, plugin: &PluginId) -> Result<Option<PluginApproval>, ForgetError> {
    if service.is_busy() {
        return Err(ForgetError::Running);
    }
    app.mutate(Change::Hidden, |database| database.forget_plugin(plugin)).ok_or(ForgetError::Locked)
}

/// Why a switch wasn't changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchError {
    /// The database is locked.
    Locked,
    /// The plugin isn't approved: it has no switch.
    NotApproved,
}

/// Turns "Allow Plugins" on or off. Off stops a running plugin operation
/// at once ([`BankService::stop_plugin_operation`]); nothing is removed.
pub fn set_allowed(app: &App, service: &BankService, allowed: bool) -> Result<(), SwitchError> {
    app.mutate(Change::Hidden, |database| database.set_plugins_allowed(allowed)).ok_or(SwitchError::Locked)?;
    if !allowed {
        service.stop_plugin_operation(None, BankFailure::PluginsOff);
    }
    Ok(())
}

/// Switches the approved plugin `plugin` on or off. Off stops a running
/// operation of it at once ([`BankService::stop_plugin_operation`]);
/// nothing is removed.
pub fn set_enabled(app: &App, service: &BankService, plugin: &PluginId, enabled: bool) -> Result<(), SwitchError> {
    let approved = app
        .mutate(Change::Hidden, |database| database.set_plugin_enabled(plugin, enabled))
        .ok_or(SwitchError::Locked)?;
    if !enabled {
        // Also if it wasn't approved (any more): fail closed.
        service.stop_plugin_operation(Some(plugin), BankFailure::PluginOff);
    }
    if approved {
        Ok(())
    } else {
        Err(SwitchError::NotApproved)
    }
}

/// Why a developer's key wasn't changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// A bank operation is running (it could be one of the key's plugins).
    /// Cancel it or let it end first.
    Running,
    /// The database is locked.
    Locked,
    /// The name is empty, too long or not a single plain line.
    BadName,
}

/// The longest name of a trusted developer, in bytes.
pub const MAX_DEVELOPER_NAME_LEN: usize = 64;

/// The name `text` the user gave a developer's key, trimmed, if it is one:
/// one plain line of at most [`MAX_DEVELOPER_NAME_LEN`] bytes.
pub fn developer_name(text: &str) -> Option<String> {
    let name = text.trim();
    let plain = !name.is_empty()
        && name.len() <= MAX_DEVELOPER_NAME_LEN
        && !name.chars().any(|c| c.is_control() || kontofux_core::text::is_invisible_format(c));
    plain.then(|| name.to_owned())
}

/// The signer `text` names: a fingerprint (64 hex digits, spaces allowed,
/// as [`fingerprint_text`] shows it) or a developer's minisign public key
/// (the base64 line of its `.pub` file); `None` if it is neither.
pub fn parse_developer_key(text: &str) -> Option<SignerId> {
    let text = text.trim();
    let hex: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut bytes = [0u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[2 * index..2 * index + 2], 16).ok()?;
        }
        return Some(SignerId::from_bytes(bytes));
    }
    signature::decode_public_key(text).map(|key| signature::signer_of(&key))
}

/// Trusts the developer key `signer` under `name` (see [`developer_name`]),
/// or renames it.
pub fn trust(app: &App, signer: SignerId, name: &str) -> Result<(), KeyError> {
    let name = developer_name(name).ok_or(KeyError::BadName)?;
    app.mutate(Change::Hidden, |database| database.trust_signer(TrustedKey { signer, name })).ok_or(KeyError::Locked)
}

/// No longer trusts the developer key `signer`: its plugins don't run
/// while it isn't trusted (their approvals stay). Refused while any bank
/// operation runs, as [`forget`] is. Returns whether it was trusted.
pub fn distrust(app: &App, service: &BankService, signer: &SignerId) -> Result<bool, KeyError> {
    if service.is_busy() {
        return Err(KeyError::Running);
    }
    app.mutate(Change::Hidden, |database| database.distrust_signer(signer)).ok_or(KeyError::Locked)
}

/// Why a plugin wasn't approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalFailed {
    Refused(ApproveError),
    /// An operation of the plugin is running: an approval could change the
    /// secret it keeps while it uses it. Let it end first.
    Running,
    /// The database is locked.
    Locked,
    /// Its signer's trust changed since it was listed: list it again.
    TrustChanged,
}

/// Whether `plugin`, listed earlier, is still trusted as it was listed.
fn trusted_as_listed(plugin: &VerifiedPlugin, registry: &PluginRegistry) -> bool {
    TrustRoots::built_in().trust(&plugin.signer, registry) == plugin.trust
}

/// Records the user's approval of `plugin` (after they saw its permissions
/// and agreed). Refused while an operation of the plugin runs.
pub fn approve_plugin(app: &App, service: &BankService, plugin: &VerifiedPlugin) -> Result<(), ApprovalFailed> {
    if service.runs_plugin(&plugin.manifest.id) {
        return Err(ApprovalFailed::Running);
    }
    let dev_mode = crate::dev_mode::is_dev_mode();
    app.mutate(Change::Hidden, |database| {
        if !trusted_as_listed(plugin, database.plugins()) {
            return Err(ApprovalFailed::TrustChanged);
        }
        approve(database, plugin, dev_mode).map_err(ApprovalFailed::Refused)
    })
    .ok_or(ApprovalFailed::Locked)?
}

/// The installed bundles, read on a worker thread with the session's
/// registry (`None` while locked, or if the worker failed).
pub fn installed(app: &App) -> impl Future<Output = Option<Vec<Listed>>> + 'static {
    read_installed(app, false)
}

/// [`installed`]; with `tidy`, an interrupted install's temporary copies
/// are removed first, unless an install runs.
fn read_installed(app: &App, tidy: bool) -> impl Future<Output = Option<Vec<Listed>>> + 'static {
    let registry = app.session().as_ref().map(|session| session.database.plugins().clone());
    let directories = app.dirs().plugin_dirs();
    let user_dir = app.dirs().user_plugins_dir();
    let dev_mode = crate::dev_mode::is_dev_mode();
    async move {
        let registry = registry?;
        let listed = crate::worker::run("plugin-catalog", move || {
            if tidy {
                let removed = install::remove_stale_temp_files(&user_dir).unwrap_or(0);
                if removed > 0 {
                    log::info!("Removed {removed} temporary plugin copies an interrupted install left");
                }
            }
            discover(
                &directories.list(),
                &ReadContext { roots: &TrustRoots::built_in(), registry: &registry, dev_mode },
            )
        })
        .await;
        match listed {
            Ok(listed) => Some(listed),
            Err(_) => {
                log::warn!("Could not read the plugin directories: the worker thread failed");
                None
            }
        }
    }
}

/// The verified plugins of `listed`.
pub fn verified(listed: &[Listed]) -> Vec<VerifiedPlugin> {
    listed
        .iter()
        .filter_map(|listed| match listed {
            Listed::Plugin(plugin) => Some((**plugin).clone()),
            _ => None,
        })
        .collect()
}

/// Reads the installed bundles (on a worker) and approves the updates
/// that need no one's say ([`apply_auto_updates`]); after unlocking and
/// after an install. Returns the bundles as listed and the plugins it
/// updated; `None` while locked.
pub async fn refresh(app: &App) -> Option<(Vec<Listed>, Vec<PluginId>)> {
    let listed = read_installed(app, true).await?;
    let dev_mode = crate::dev_mode::is_dev_mode();
    // Trust taken back meanwhile counts; nothing is updated while plugins
    // aren't allowed.
    let updates = app.with_database(|database| {
        if !database.plugins().allowed() {
            return Vec::new();
        }
        verified(&listed)
            .into_iter()
            .filter(|plugin| trusted_as_listed(plugin, database.plugins()))
            .filter(|plugin| approval_state(database, plugin) == ApprovalState::AutoUpdate)
            .collect::<Vec<_>>()
    })?;
    // The database changes (and is saved) only if something is updated.
    let updated = if updates.is_empty() {
        Vec::new()
    } else {
        app.mutate(Change::Hidden, |database| apply_auto_updates(database, &updates, dev_mode))?
    };
    if !updated.is_empty() {
        log::info!("Plugins updated by themselves: {updated:?}");
    }
    Some((listed, updated))
}

/// Installs the bundle file `source` (chosen by the user) into the user's
/// plugin directory, on a worker thread ([`install::install`]). Approves
/// nothing by itself but an update that needs no one's say ([`refresh`]).
pub fn install_file(app: &App, source: PathBuf) -> impl Future<Output = Result<Installed, InstallError>> + 'static {
    let registry = app.session().as_ref().map(|session| session.database.plugins().clone());
    let user_dir = app.dirs().user_plugins_dir();
    let dev_mode = crate::dev_mode::is_dev_mode();
    let app = app.clone();
    async move {
        let registry = registry.ok_or(InstallError::Locked)?;
        let installed = crate::worker::run("plugin-install", move || {
            let context = ReadContext { roots: &TrustRoots::built_in(), registry: &registry, dev_mode };
            install::install(&source, &user_dir, &context)
        })
        .await
        .map_err(|_| InstallError::Io(std::io::ErrorKind::Other))??;
        refresh(&app).await;
        Ok(installed)
    }
}

/// Removes the bundle file `path` from the user's plugin directory, on a
/// worker thread ([`install::remove`]). The database is left as it is: the
/// plugin's approval and connections stay ("Plugin not installed").
pub fn remove_file(app: &App, path: PathBuf) -> impl Future<Output = Result<(), RemoveError>> + 'static {
    let user_dir = app.dirs().user_plugins_dir();
    async move {
        crate::worker::run("plugin-remove", move || install::remove(&path, &user_dir))
            .await
            .map_err(|_| RemoveError::Io(std::io::ErrorKind::Other))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_bundles::TestKey;

    #[test]
    fn a_developer_key_is_named_by_its_fingerprint_or_its_public_key() {
        let key = TestKey::new();
        let fingerprint = fingerprint_text(&key.signer());
        let public_key = <base64ct::Base64 as base64ct::Encoding>::encode_string(&key.public_key());

        assert_eq!(parse_developer_key(&fingerprint), Some(key.signer()));
        assert_eq!(parse_developer_key(&format!("  {}\n", fingerprint.replace(' ', ""))), Some(key.signer()));
        assert_eq!(parse_developer_key(&fingerprint.to_uppercase()), Some(key.signer()));
        assert_eq!(parse_developer_key(&public_key), Some(key.signer()));
        for wrong in
            ["", "abc", &fingerprint[..fingerprint.len() - 1], &format!("{fingerprint}0"), "g".repeat(64).as_str()]
        {
            assert_eq!(parse_developer_key(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_developer_s_name_is_one_plain_line() {
        assert_eq!(developer_name("  Erika Mustermann "), Some("Erika Mustermann".into()));
        assert_eq!(developer_name(&"e".repeat(MAX_DEVELOPER_NAME_LEN)).map(|name| name.len()), Some(64));
        for wrong in ["", "   ", "Erika\nMustermann", "Erika\u{202e}", &"e".repeat(MAX_DEVELOPER_NAME_LEN + 1)] {
            assert_eq!(developer_name(wrong), None, "{wrong:?}");
        }
    }
}
