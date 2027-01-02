/* gate.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Whether a plugin may run for a request: the one check in front of every
//! start of a plugin host ([`gate`]). It fails closed, before any process
//! starts, unless all of these hold:
//!
//! 1. the request is one a plugin serves (its capabilities, setting up a
//!    login, refreshing its accounts, fetching balances and transactions):
//!    plugins only read, so orders, statements and securities are refused
//!    whatever a plugin claims ([`BankFailure::NotForPlugins`]);
//! 2. the plugin is the request's own (its connection's plugin and signer);
//! 3. outside dev mode, it is neither a demo plugin nor unsigned
//!    ([`BankFailure::DemoOnly`]);
//! 4. this build has a plugin host ([`BankFailure::NoPluginHost`]);
//! 5. "Allow Plugins" is on ([`BankFailure::PluginsOff`]);
//! 6. the plugin id's single approval exists
//!    ([`BankFailure::PluginNeedsApproval`]), is of the connection's signer
//!    ([`BankFailure::PluginSignerChanged`]: "Set Up Again") and is switched
//!    on ([`BankFailure::PluginOff`]);
//! 7. a bundle of that id and signer is installed
//!    ([`BankFailure::PluginMissing`]), exactly the approved one (its hash
//!    and permissions), and its signer is still trusted;
//! 8. the request carries only its own connection's data
//!    ([`BankFailure::StateMismatch`]): the stored connection it names, only
//!    that connection's accounts, and for a new login a reference no
//!    connection or state has, and only one the app chose (`p1.…`).
//!
//! The plugin is taken from the request's own connection kind
//! ([`PluginTarget::of_request`]), so this works for a setup too, where no
//! connection is stored yet; a request of no connection (a plugin's
//! capabilities) names its plugin explicitly. A plugin kind never falls back
//! to the bank helper.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use kontofux_banking::plugin::{PluginCode, PluginGrant, PluginLink};
use kontofux_banking::{Prompt, Request, SetupRequest};
use kontofux_core::plugin::PluginLogin;
use kontofux_core::plugin::{PluginCredentials, PluginId, PluginKind, SignerId, PLUGIN_LOGIN_REF_RANDOM_BYTES};
use kontofux_core::{Database, LoginPermission, PluginApproval, PluginPermissions, PluginRegistry};

use super::catalog::VerifiedPlugin;
use super::signature::{Signer, Trust, TrustRoots, UNSIGNED_SIGNER};
use crate::bank_service::{stored_connections, BankFailure};

/// What the ids of demo plugins start with: they run only in dev mode.
pub const DEMO_PREFIX: &str = "demo-";

/// The plugin a request is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginTarget {
    pub plugin: PluginId,
    pub signer: SignerId,
}

impl PluginTarget {
    /// The plugin of the request's own connection or new login; `None` if
    /// it is no plugin's.
    pub fn of_request(request: &Request) -> Option<Self> {
        let login = request.connection_kind()?.plugin()?;
        Some(Self { plugin: login.plugin.clone(), signer: login.signer })
    }
}

/// What the gate looks at.
pub struct GateContext<'a> {
    /// This build's plugin host, if it has one.
    pub host: Option<&'a Path>,
    pub dev_mode: bool,
    /// The unlocked database: the approvals, trusted keys, connections.
    pub database: &'a Database,
    /// The installed bundles that were verified ([`super::catalog`]).
    pub installed: &'a [VerifiedPlugin],
    pub roots: &'a TrustRoots,
}

/// A plugin host the gate let start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLaunch {
    pub host: PathBuf,
    /// The approved bundle, whose code [`super::catalog::load_code`] reads
    /// again (and checks) right before it is sent.
    pub bundle: VerifiedPlugin,
    /// The approval it runs under.
    pub approval: PluginApproval,
    pub dev_mode: bool,
}

/// Whether a plugin may serve `request` at all: plugins read accounts,
/// nothing else.
fn served_by_plugins(request: &Request) -> bool {
    match request {
        Request::Capabilities => true,
        Request::Setup(setup) => {
            matches!(setup, SetupRequest::CreateLogin { .. } | SetupRequest::RefreshAccounts { .. })
        }
        Request::FetchAccountData { fetch, .. } => {
            fetch.statements.is_empty()
                && fetch.accounts.iter().all(|account| !account.holdings && account.depot_movements.is_none())
        }
        Request::FetchStatements { .. }
        | Request::ImportFile(_)
        | Request::PrepareOrder { .. }
        | Request::SubmitOrder { .. }
        | Request::ListStandingOrders { .. }
        | Request::ListScheduledTransfers { .. }
        | Request::ListReturnableDebits { .. }
        | Request::ListTrustedPayees { .. }
        | Request::ListExemptionOrders { .. } => false,
    }
}

/// Whether `plugin` is a demo plugin, which runs only in dev mode.
pub fn is_demo(plugin: &PluginId) -> bool {
    plugin.as_str().starts_with(DEMO_PREFIX)
}

/// Decides whether the plugin `target` may run `request` (see the module
/// documentation); fails before anything starts.
pub fn gate(request: &Request, target: &PluginTarget, context: &GateContext<'_>) -> Result<PluginLaunch, BankFailure> {
    if !served_by_plugins(request) {
        return Err(BankFailure::NotForPlugins);
    }
    if let Some(kind) = request.connection_kind() {
        let own = kind.plugin().is_some_and(|login| login.plugin == target.plugin && login.signer == target.signer);
        if !own {
            return Err(BankFailure::StateMismatch("the request is another plugin's".into()));
        }
    }
    if !context.dev_mode && (is_demo(&target.plugin) || target.signer == UNSIGNED_SIGNER) {
        return Err(BankFailure::DemoOnly);
    }
    let Some(host) = context.host else {
        return Err(BankFailure::NoPluginHost);
    };
    let registry = context.database.plugins();
    if !registry.allowed() {
        return Err(BankFailure::PluginsOff);
    }
    let Some(approval) = registry.approval(&target.plugin) else {
        return Err(BankFailure::PluginNeedsApproval);
    };
    if approval.signer != target.signer {
        return Err(BankFailure::PluginSignerChanged);
    }
    if !approval.enabled {
        return Err(BankFailure::PluginOff);
    }
    let mut bundles = context
        .installed
        .iter()
        .filter(|bundle| bundle.manifest.id == approval.plugin && bundle.signer.id() == approval.signer)
        .peekable();
    if bundles.peek().is_none() {
        return Err(BankFailure::PluginMissing);
    }
    let approved = bundles.find(|bundle| {
        bundle.manifest_hash == approval.bundle_hash && bundle.manifest.permissions == approval.permissions
    });
    let Some(bundle) = approved else {
        return Err(BankFailure::PluginNeedsApproval);
    };
    if !is_trusted(context.roots, &bundle.signer, registry, context.dev_mode) {
        return Err(BankFailure::PluginNeedsApproval);
    }
    carries_only_its_own(context.database, request, approval)?;
    Ok(PluginLaunch {
        host: host.to_path_buf(),
        bundle: bundle.clone(),
        approval: approval.clone(),
        dev_mode: context.dev_mode,
    })
}

/// Whether a bundle of `signer` may run: signed by the project or a
/// developer the user trusts, or unsigned in dev mode.
fn is_trusted(roots: &TrustRoots, signer: &Signer, registry: &PluginRegistry, dev_mode: bool) -> bool {
    match roots.trust(signer, registry) {
        Trust::Project | Trust::Developer(_) => true,
        Trust::Unsigned => dev_mode,
        Trust::Untrusted => false,
    }
}

/// Whether what the gate let run (`launch`) still holds: "Allow Plugins"
/// is on, the plugin's approval is the same and switched on, and its
/// signer is still trusted. Checked right before the plugin is sent and
/// right before its request: switching a plugin off (or distrusting its
/// developer) while its host starts stops it.
pub fn still_approved(database: &Database, launch: &PluginLaunch, roots: &TrustRoots) -> Result<(), BankFailure> {
    let registry = database.plugins();
    if !registry.allowed() {
        return Err(BankFailure::PluginsOff);
    }
    match registry.approval(&launch.approval.plugin) {
        None => return Err(BankFailure::PluginNeedsApproval),
        Some(current) if !current.enabled => return Err(BankFailure::PluginOff),
        Some(current) if *current != launch.approval => return Err(BankFailure::PluginNeedsApproval),
        Some(_) => {}
    }
    if !is_trusted(roots, &launch.bundle.signer, registry, launch.dev_mode) {
        return Err(BankFailure::PluginNeedsApproval);
    }
    Ok(())
}

/// What the plugin host is sent for `launch`: the approved bundle's `code`
/// (read again and checked by [`super::catalog::load_code`]), and what the
/// user's approval grants, taken from the approval, never from the bundle
/// or the plugin.
pub fn plugin_code(launch: &PluginLaunch, code: Vec<u8>) -> PluginCode {
    PluginCode {
        plugin: launch.approval.plugin.clone(),
        signer: launch.approval.signer,
        version: launch.bundle.manifest.version,
        api: launch.bundle.manifest.api,
        grant: grant(&launch.approval.permissions),
        code,
    }
}

/// What `permissions` grant a plugin in its host: its kind, hosts and
/// secret, its logins' ids and the links it declares.
pub fn grant(permissions: &PluginPermissions) -> PluginGrant {
    let links = &permissions.links;
    let declared =
        [(PluginLink::Renew, &links.renew), (PluginLink::Revoke, &links.revoke), (PluginLink::Help, &links.help)];
    PluginGrant {
        kind: permissions.kind,
        hosts: permissions.hosts.clone(),
        credentials: permissions.credentials,
        logins: permissions.logins.iter().map(|login| login.id.clone()).collect(),
        links: declared.into_iter().filter(|(_, url)| url.is_some()).map(|(link, _)| link).collect(),
    }
}

/// Whether a plugin approved with `permissions` may ask `prompt`: a code
/// (TAN) or an approval in the provider's app always; its secret only in
/// the kind it declared, and never a website plugin (only the sign-in
/// window gets a website's password); the sign-in window only a website
/// plugin, for one of its declared logins; never a payee warning (plugins
/// send no orders).
pub fn prompt_permitted(permissions: &PluginPermissions, prompt: &Prompt) -> bool {
    let aggregator_secret =
        |declared| permissions.kind == PluginKind::Aggregator && permissions.credentials == declared;
    match prompt {
        Prompt::Tan(_) | Prompt::Decoupled(_) => true,
        Prompt::Secret(_) => aggregator_secret(PluginCredentials::Password),
        Prompt::Credential(_) => aggregator_secret(PluginCredentials::CredentialBundle),
        Prompt::OpenLink(prompt) => link_address(permissions, prompt.link).is_some(),
        Prompt::SignIn(prompt) => declared_login(permissions, &prompt.login).is_some(),
        Prompt::PayeeVerification(_) => false,
    }
}

/// The login `id` of the approved `permissions`, if it is a website
/// plugin's and declared: what a plugin's sign-in opens, never an address
/// of the plugin's.
pub fn declared_login<'p>(permissions: &'p PluginPermissions, id: &str) -> Option<&'p LoginPermission> {
    if permissions.kind != PluginKind::Website {
        return None;
    }
    permissions.logins.iter().find(|login| login.id == id)
}

/// The address of the page `link` of the approved `permissions`, if it
/// declares one: what a plugin's link prompt opens, never an address of
/// the plugin's.
pub fn link_address(permissions: &PluginPermissions, link: PluginLink) -> Option<&str> {
    match link {
        PluginLink::Renew => permissions.links.renew.as_deref(),
        PluginLink::Revoke => permissions.links.revoke.as_deref(),
        PluginLink::Help => permissions.links.help.as_deref(),
    }
}

/// Data minimisation: `request` names only its own stored connection and
/// that connection's accounts; a new login names a reference nothing in
/// the database has.
fn carries_only_its_own(database: &Database, request: &Request, approval: &PluginApproval) -> Result<(), BankFailure> {
    let mismatch = |detail: &str| Err(BankFailure::StateMismatch(detail.into()));
    let backend = approval.plugin.backend_id();
    if let Request::Setup(SetupRequest::CreateLogin { .. }) = request {
        // Only under a reference the app chose.
        let Some(login) = request.new_login_ref().filter(|login| kontofux_core::plugin::is_plugin_login_ref(login))
        else {
            return mismatch("a new plugin login needs the reference the app chose");
        };
        let used = database.bank_connections.iter().any(|connection| connection.backend_ref.as_deref() == Some(login))
            || database.backend_states.iter().any(|state| state.login == login);
        return if used { mismatch("the new login's reference is in use") } else { Ok(()) };
    }
    let Some(connection) = request.connection() else {
        return Ok(());
    };
    let mut stored = stored_connections(database, connection);
    let (Some(stored), None) = (stored.next(), stored.next()) else {
        return mismatch("the request names no single stored connection");
    };
    if stored.backend != backend {
        return mismatch("the connection belongs to another backend");
    }
    if let Request::FetchAccountData { fetch, .. } = request {
        let own: Vec<_> = database
            .account_links
            .iter()
            .filter(|link| link.connection_id == stored.id)
            .map(|link| kontofux_banking_app::sync::account_ref(stored, link))
            .collect();
        if !fetch.accounts.iter().all(|account| own.contains(&account.account)) {
            return mismatch("an account of another connection");
        }
    }
    Ok(())
}

/// A new reference for a plugin login: `p1.` and
/// [`PLUGIN_LOGIN_REF_RANDOM_BYTES`] random bytes in unpadded URL-safe
/// base64. The app chooses it, never the plugin
/// ([`kontofux_core::plugin::is_plugin_login_ref`]).
pub fn new_login_ref() -> Result<String, getrandom::Error> {
    use base64ct::{Base64UrlUnpadded, Encoding};
    let mut random = [0u8; PLUGIN_LOGIN_REF_RANDOM_BYTES];
    getrandom::fill(&mut random)?;
    Ok(format!("{}{}", kontofux_core::plugin::PLUGIN_LOGIN_REF_PREFIX, Base64UrlUnpadded::encode_string(&random)))
}

/// The request that sets up the plugin login `login`, named `name`, under
/// a reference the app chose ([`new_login_ref`]).
pub fn create_login_request(name: String, login: PluginLogin) -> Result<Request, getrandom::Error> {
    let kind = kontofux_core::ConnectionKind::Plugin(login);
    Ok(Request::Setup(SetupRequest::CreateLogin { name, kind, login: Some(new_login_ref()?) }))
}

/// Where dev mode's plugin host finds its loopback test server and the
/// certificate authority it trusts there.
pub const TEST_SERVER_ENV_VARS: [&str; 2] = ["KONTOFUX_PLUGIN_TEST_SERVER", "KONTOFUX_PLUGIN_TEST_CA"];

/// What the plugin host gets of the app's environment: its log filter,
/// locale and time zone; in dev mode also its test server
/// ([`TEST_SERVER_ENV_VARS`]), which outside dev mode never reaches it.
pub fn plugin_host_environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    dev_mode: bool,
) -> Vec<(OsString, OsString)> {
    const PASSED: [&str; 4] = ["KONTOFUX_LOG", "LANG", "LANGUAGE", "TZ"];
    vars.into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                PASSED.contains(&name) || name.starts_with("LC_") || (dev_mode && TEST_SERVER_ENV_VARS.contains(&name))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
