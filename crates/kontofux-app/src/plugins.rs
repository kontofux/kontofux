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
//! Forgetting a plugin ([`forget`]) is refused while a bank operation runs
//! (any, which covers the plugin's own), so nothing of the forgotten signer
//! can be written back afterwards.

pub mod approval;
pub mod bundle;
pub mod catalog;
pub mod dev_seed;
pub mod gate;
pub mod manifest;
pub mod signature;
#[cfg(test)]
mod test_bundles;

pub use approval::{apply_auto_updates, approval_state, approve, ApprovalState, ApproveError, PermissionChanges};
pub use catalog::{discover, load_code, read_bundle, CodeError, Listed, Problem, ReadContext, VerifiedPlugin};
pub use gate::{
    create_login_request, gate, grant, new_login_ref, plugin_code, plugin_host_environment, prompt_permitted,
    still_approved, GateContext, PluginLaunch, PluginTarget,
};
pub use manifest::Manifest;
pub use signature::{fingerprint_text, key_id_text, Signer, Trust, TrustRoots};

use kontofux_core::plugin::PluginId;
use kontofux_core::PluginApproval;

use crate::application::App;
use crate::bank_service::BankService;
use crate::change::Change;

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
