/* plugins_page.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What Preferences → Plugins shows and says, the same in every app: one
// entry per plugin (its installed bundle, its approval, its connections),
// the bundle files that can't be used, the trusted developers, and what
// approving, switching off, forgetting, removing and installing ask and
// say. The commands are `crate::plugins`'s; the GNOME app's
// `plugins_page` shows them.
//
// A signer is always shown by its fingerprint (the SHA-256 of its key);
// the key id a minisign key names is shown only beside it, as
// "unverified": anyone can make a key with any id.

use std::path::{Path, PathBuf};

use kontofux_core::plugin::{PluginCredentials, PluginId, PluginKind, SignerId};
use kontofux_core::{AccountType, BankConnection, Database, PluginApproval, PluginPermissions};

use crate::bank_service::BankFailure;
use crate::i18n::{gettext, ngettext};
use crate::message::{Question, UserMessage};
use crate::plugins::install::{is_user_installed, InstallError, Installed, RemoveError};
use crate::plugins::{
    approval_state, fingerprint_text, gate, key_id_text, ApprovalFailed, ApprovalState, ApproveError, GateContext,
    KeyError, Listed, PermissionChanges, PluginTarget, Problem, SwitchError, Trust, TrustRoots, VerifiedPlugin,
};

/// What the page says besides its entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginsPageTexts {
    pub title: String,
    /// While the database is locked.
    pub unlock_to_manage: String,
    /// In a build without the plugin host.
    pub no_plugin_host: String,
    pub allow: String,
    pub allow_subtitle: String,
    pub plugins_group: String,
    pub no_plugins: String,
    pub install: String,
    pub trusted_developers: String,
    pub files_group: String,
    pub files_description: String,
    /// A plugin's buttons.
    pub review: String,
    pub remove: String,
    pub forget: String,
    /// The accessible label of a plugin's switch.
    pub enabled: String,
    /// The file chooser's title and filter name.
    pub choose_file: String,
    pub bundle_filter: String,
    /// The tooltip of a file's remove button.
    pub remove_tooltip: String,
    /// The detail row listing a plugin's connections.
    pub connections: String,
    pub approved: String,
    pub forgotten: String,
    pub only_local_files: String,
}

impl PluginsPageTexts {
    pub fn new() -> Self {
        PluginsPageTexts {
            title: gettext("Plugins"),
            unlock_to_manage: gettext("Unlock Kontofux to manage plugins."),
            no_plugin_host: gettext("This build of Kontofux has no plugin support."),
            allow: gettext("_Allow Plugins"),
            allow_subtitle: gettext(
                "Plugins can send the data of their connections to the hosts they list. Off, no plugin runs and nothing is sent to any.",
            ),
            plugins_group: gettext("Installed Plugins"),
            no_plugins: gettext("No plugins are installed."),
            install: gettext("_Install from File…"),
            trusted_developers: gettext("_Trusted Developers…"),
            files_group: gettext("Other Plugin Files"),
            files_description: gettext("Files in the plugin folders that Kontofux doesn't use."),
            review: gettext("_Review…"),
            remove: gettext("Re_move"),
            forget: gettext("_Forget Plugin…"),
            enabled: gettext("Turned On"),
            choose_file: gettext("Install Plugin"),
            bundle_filter: gettext("Kontofux Plugins"),
            remove_tooltip: gettext("Remove"),
            connections: gettext("Connections"),
            approved: gettext("Plugin approved"),
            forgotten: gettext("Plugin forgotten"),
            only_local_files: gettext("Only local files can be installed."),
        }
    }
}

impl Default for PluginsPageTexts {
    fn default() -> Self {
        Self::new()
    }
}

/// One plugin: its bundle in use (or the one to review), its approval and
/// its connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginItem {
    pub id: PluginId,
    pub title: String,
    /// Version, kind and signer in one line.
    pub subtitle: String,
    /// What needs the user, if anything ("Not approved", "Not installed",
    /// …).
    pub status: Option<String>,
    /// Its approval's switch, if it is approved.
    pub enabled: Option<bool>,
    /// The bundle the user may approve, with what approving it means.
    pub review: Option<(VerifiedPlugin, ApprovalState)>,
    /// Title and value rows of its details.
    pub details: Vec<(String, String)>,
    /// The names of its connections.
    pub connections: Vec<String>,
    /// Its bundle file the user installed (may be removed).
    pub removable: Option<PathBuf>,
    /// It has an approval to forget.
    pub forgettable: bool,
    /// An aggregator: its service may keep the consent the user gave it.
    pub aggregator: bool,
    /// Where the consent is revoked, from its approval or manifest.
    pub revoke: Option<String>,
}

/// A bundle file Kontofux doesn't use: another version of a plugin, one
/// whose signer isn't trusted, an unsigned or a damaged one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub title: String,
    pub subtitle: String,
    /// Its signer's fingerprint and (unverified) key id, if it is signed.
    pub signer: Option<String>,
    /// The file, if the user installed it (may be removed).
    pub removable: Option<PathBuf>,
    /// The bundle the user may approve instead of the one in use.
    pub review: Option<(VerifiedPlugin, ApprovalState)>,
}

/// The page's entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginList {
    pub plugins: Vec<PluginItem>,
    pub files: Vec<FileItem>,
}

/// Whether the user may approve a bundle in `state`.
pub fn approvable(state: &ApprovalState) -> bool {
    matches!(
        state,
        ApprovalState::New
            | ApprovalState::AutoUpdate
            | ApprovalState::NewPermissions(_)
            | ApprovalState::Older { .. }
            | ApprovalState::SameVersionChanged
    )
}

/// "Website" or "Account Service".
pub fn kind_label(kind: PluginKind) -> String {
    match kind {
        PluginKind::Website => gettext("Website"),
        PluginKind::Aggregator => gettext("Account Service"),
    }
}

/// Who signed a bundle, as far as Kontofux trusts them.
pub fn trust_label(trust: &Trust) -> String {
    match trust {
        Trust::Project => gettext("Kontofux project"),
        Trust::Developer(name) => gettext("Trusted developer “{name}”").replace("{name}", name),
        Trust::Untrusted => gettext("Unknown developer"),
        Trust::Unsigned => gettext("Unsigned (development only)"),
    }
}

/// A signer for people to compare: its fingerprint and, marked as
/// unverified, its key id.
pub fn signer_text(signer: &SignerId, key_id: Option<&[u8; 8]>) -> String {
    let fingerprint = gettext("Fingerprint {fingerprint}").replace("{fingerprint}", &fingerprint_text(signer));
    match key_id {
        Some(key_id) => {
            let id = gettext("key id {key_id} (unverified)").replace("{key_id}", &key_id_text(key_id));
            format!("{fingerprint}\n{id}")
        }
        None => fingerprint,
    }
}

fn verified_signer_text(plugin: &VerifiedPlugin) -> Option<String> {
    match plugin.signer {
        crate::plugins::signature::Signer::Key { signer, key_id } => Some(signer_text(&signer, Some(&key_id))),
        crate::plugins::signature::Signer::Unsigned => None,
    }
}

/// Why a bundle file can't be used.
pub fn problem_text(problem: &Problem) -> String {
    match problem {
        Problem::NotAFile => gettext("Not a plugin file."),
        Problem::Bundle(_) => gettext("The file is damaged or not a plugin."),
        Problem::Signature(_) => gettext("Its signature is not valid."),
        Problem::Manifest(_) => gettext("Its description of itself is not valid."),
        Problem::NeedsKontofux(version) => {
            gettext("It needs Kontofux {version} or newer.").replace("{version}", &version.to_string())
        }
        Problem::NeedsNewerKontofux => gettext("It needs a newer version of Kontofux."),
    }
}

/// What a bundle's approval state means for the user, if anything.
pub fn state_text(state: &ApprovalState) -> Option<String> {
    Some(match state {
        ApprovalState::Approved => return None,
        ApprovalState::New => gettext("Not approved yet."),
        ApprovalState::AutoUpdate => gettext("An update to approve."),
        ApprovalState::NewPermissions(_) => gettext("An update that asks for more: review it."),
        ApprovalState::Older { highest } => gettext("An older version than the one you approved ({version}).")
            .replace("{version}", &highest.to_string()),
        ApprovalState::SameVersionChanged => gettext("Changed since you approved it: review it."),
        ApprovalState::Conflict { approved } => {
            gettext("Conflicts with the approved plugin of the same name by another developer ({fingerprint}). Forget that one first to use this one.")
                .replace("{fingerprint}", &fingerprint_text(approved))
        }
        ApprovalState::KindChanged { .. } => {
            gettext("Another kind of plugin than the approved one of the same name. Forget that one first to use this one.")
        }
    })
}

/// The bundle of plugin `approval`'s id (from `bundles`, all of that id)
/// the page shows: the approved one, else the newest of its signer, else
/// the newest.
fn primary<'a>(bundles: &[&'a VerifiedPlugin], approval: Option<&PluginApproval>) -> Option<&'a VerifiedPlugin> {
    let newest = |of_signer: bool| {
        bundles
            .iter()
            .filter(|bundle| !of_signer || approval.is_some_and(|approval| approval.signer == bundle.signer.id()))
            .max_by_key(|bundle| bundle.manifest.version)
            .copied()
    };
    approval
        .and_then(|approval| bundles.iter().find(|bundle| bundle.manifest_hash == approval.bundle_hash).copied())
        .or_else(|| newest(true))
        .or_else(|| newest(false))
}

fn connections_of<'a>(database: &'a Database, plugin: &PluginId) -> impl Iterator<Item = &'a BankConnection> + 'a {
    let plugin = plugin.clone();
    database.bank_connections.iter().filter(move |connection| {
        connection.kind.plugin().is_some_and(|login| login.plugin == plugin)
            || connection.backend == plugin.backend_id()
    })
}

/// The detail rows of `permissions` (and, if known, of its manifest).
fn permission_rows(permissions: &PluginPermissions, plugin: Option<&VerifiedPlugin>) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    rows.push((gettext("Sends Data To"), permissions.hosts.join(", ")));
    if !permissions.login_hosts.is_empty() {
        rows.push((gettext("Sign-in Pages"), permissions.login_hosts.join(", ")));
    }
    rows.push((gettext("Reads"), account_types_text(&permissions.account_types)));
    rows.push((gettext("Keeps"), credentials_text(permissions.credentials, permissions.kind)));
    for (title, link) in [
        (gettext("Renew Consent"), &permissions.links.renew),
        (gettext("Revoke Consent"), &permissions.links.revoke),
        (gettext("Help"), &permissions.links.help),
    ] {
        if let Some(link) = link {
            rows.push((title, link.clone()));
        }
    }
    if let Some(plugin) = plugin {
        let about = &plugin.manifest.about;
        rows.push((gettext("Licence"), about.license.clone()));
        rows.push((gettext("Source"), about.source.clone()));
        if !about.maintainers.is_empty() {
            rows.push((gettext("Maintainers"), about.maintainers.join(", ")));
        }
        if let Some(tested) = about.tested {
            rows.push((gettext("Last Tested"), crate::dates::format_date(tested)));
        }
        rows.push((gettext("Signed By"), trust_label(&plugin.trust)));
        if let Some(signer) = verified_signer_text(plugin) {
            rows.push((gettext("Signer"), signer));
        }
        rows.push((gettext("File"), plugin.file_name.clone()));
    }
    rows
}

/// The account types, as the account dialog names them.
fn account_types_text(types: &[AccountType]) -> String {
    let names: Vec<String> = types
        .iter()
        .map(|account_type| {
            crate::account_dialog::ACCOUNT_TYPES
                .iter()
                .find(|(candidate, _)| candidate == account_type)
                .map_or_else(|| format!("{account_type:?}"), |(_, label)| gettext(label))
        })
        .collect();
    names.join(", ")
}

/// What a plugin's connections keep for it.
fn credentials_text(credentials: PluginCredentials, kind: PluginKind) -> String {
    match (credentials, kind) {
        (PluginCredentials::None, _) => gettext("Nothing secret"),
        (PluginCredentials::Password, PluginKind::Website) => {
            gettext("Your password, if you want; only Kontofux's sign-in window fills it in")
        }
        (PluginCredentials::Password, PluginKind::Aggregator) => gettext("Your password for the service, if you want"),
        (PluginCredentials::CredentialBundle, _) => gettext("Your access credentials for the service"),
    }
}

/// The entries of the page for the bundles `listed` (as the catalog read
/// them) and the approvals and connections of `database`; `user_dir` is
/// the user's plugin directory (its files may be removed).
pub fn plugin_list(database: &Database, listed: &[Listed], user_dir: &Path) -> PluginList {
    let registry = database.plugins();
    let verified: Vec<&VerifiedPlugin> = listed
        .iter()
        .filter_map(|listed| match listed {
            Listed::Plugin(plugin) => Some(plugin.as_ref()),
            _ => None,
        })
        .collect();
    let mut ids: Vec<PluginId> = Vec::new();
    for id in verified.iter().map(|plugin| &plugin.manifest.id).chain(registry.approvals().iter().map(|a| &a.plugin)) {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    let mut list = PluginList::default();
    let removable = |path: &Path| is_user_installed(path, user_dir).then(|| path.to_path_buf());
    for id in ids {
        let approval = registry.approval(&id);
        let bundles: Vec<&VerifiedPlugin> =
            verified.iter().filter(|plugin| plugin.manifest.id == id).copied().collect();
        let shown = primary(&bundles, approval);
        let state = shown.map(|plugin| approval_state(database, plugin));
        let connections: Vec<String> = connections_of(database, &id).map(|c| c.name.clone()).collect();
        let permissions = approval.map(|approval| &approval.permissions).or(shown.map(|p| &p.manifest.permissions));
        let kind = permissions.map_or(PluginKind::Website, |permissions| permissions.kind);
        let version = shown.map(|plugin| plugin.manifest.version).or(approval.map(|a| a.highest_version));
        let mut subtitle = vec![version.map(|version| version.to_string()).unwrap_or_default(), kind_label(kind)];
        subtitle.extend(shown.map(|plugin| trust_label(&plugin.trust)));
        subtitle.retain(|part| !part.is_empty());
        // Its bundle is there, but its developer's trust was taken back.
        let distrusted = approval.is_some_and(|approval| {
            listed.iter().any(|listed| matches!(listed, Listed::Untrusted { signer, .. } if *signer == approval.signer))
        });
        let status = match (approval, shown, &state) {
            (Some(_), None, _) if distrusted => Some(gettext(
                "Its developer is no longer trusted, so it doesn't run. Add them again under Trusted Developers to use it.",
            )),
            (Some(_), None, _) => Some(gettext("Not installed. Its connections stay; install it again to use them.")),
            (Some(approval), Some(_), _) if !approval.enabled => Some(gettext("Turned off.")),
            (_, _, Some(state)) => state_text(state),
            _ => None,
        };
        let details = match permissions {
            Some(permissions) => permission_rows(permissions, shown),
            None => Vec::new(),
        };
        let revoke = permissions.and_then(|permissions| permissions.links.revoke.clone());
        list.plugins.push(PluginItem {
            title: shown.map_or_else(|| id.to_string(), |plugin| plugin.manifest.name.clone()),
            subtitle: subtitle.join(" · "),
            status,
            enabled: approval.map(|approval| approval.enabled),
            review: shown
                .zip(state)
                .filter(|(_, state)| approvable(state))
                .map(|(plugin, state)| (plugin.clone(), state)),
            details,
            connections,
            removable: shown.and_then(|plugin| removable(&plugin.path)),
            forgettable: approval.is_some(),
            aggregator: kind == PluginKind::Aggregator,
            revoke,
            id,
        });
        for other in bundles.iter().filter(|bundle| Some(**bundle) != shown) {
            let state = approval_state(database, other);
            let mut subtitle = format!("{} {}", other.manifest.name, other.manifest.version);
            if let Some(text) = state_text(&state) {
                subtitle = format!("{subtitle} · {text}");
            }
            list.files.push(FileItem {
                title: other.file_name.clone(),
                subtitle,
                signer: verified_signer_text(other),
                removable: removable(&other.path),
                review: approvable(&state).then(|| ((*other).clone(), state)),
            });
        }
    }
    for listed in listed {
        let (subtitle, signer) = match listed {
            Listed::Plugin(_) => continue,
            Listed::Untrusted { signer, key_id, .. } => (
                gettext("Signed by a developer you don't trust yet. Compare the fingerprint with the one the developer published, then add it under Trusted Developers."),
                Some(signer_text(signer, Some(key_id))),
            ),
            Listed::Unsigned { .. } => (gettext("Unsigned: only for development."), None),
            Listed::Unusable { problem, .. } => (problem_text(problem), None),
        };
        list.files.push(FileItem {
            title: listed.file_name().to_owned(),
            subtitle,
            signer,
            removable: removable(listed.path()),
            review: None,
        });
    }
    list
}

/// The bullet lines of what `permissions` let a plugin do.
fn permission_lines(permissions: &PluginPermissions) -> Vec<String> {
    let mut lines =
        vec![gettext("Send the data of its connections to: {hosts}").replace("{hosts}", &permissions.hosts.join(", "))];
    if !permissions.login_hosts.is_empty() {
        lines
            .push(gettext("Show these sign-in pages: {hosts}").replace("{hosts}", &permissions.login_hosts.join(", ")));
    }
    if !permissions.account_types.is_empty() {
        lines.push(
            gettext("Read accounts of these kinds: {types}")
                .replace("{types}", &account_types_text(&permissions.account_types)),
        );
    }
    lines.push(
        gettext("Keep: {secret}").replace("{secret}", &credentials_text(permissions.credentials, permissions.kind)),
    );
    let links: Vec<&String> =
        [&permissions.links.renew, &permissions.links.revoke, &permissions.links.help].into_iter().flatten().collect();
    if !links.is_empty() {
        let links: Vec<&str> = links.iter().map(|link| link.as_str()).collect();
        lines.push(gettext("Offer to open: {pages}").replace("{pages}", &links.join(", ")));
    }
    lines
}

/// The bullet lines of what `changes` add.
fn change_lines(changes: &PermissionChanges, kind: PluginKind) -> Vec<String> {
    let mut lines = Vec::new();
    if !changes.hosts.is_empty() {
        lines.push(gettext("Send data to: {hosts}").replace("{hosts}", &changes.hosts.join(", ")));
    }
    if !changes.login_hosts.is_empty() {
        lines.push(gettext("Show these sign-in pages: {hosts}").replace("{hosts}", &changes.login_hosts.join(", ")));
    }
    if !changes.logins.is_empty() {
        let starts: Vec<&str> = changes.logins.iter().map(|login| login.start.as_str()).collect();
        lines.push(gettext("Sign in at: {pages}").replace("{pages}", &starts.join(", ")));
    }
    if !changes.account_types.is_empty() {
        lines.push(
            gettext("Read accounts of these kinds: {types}")
                .replace("{types}", &account_types_text(&changes.account_types)),
        );
    }
    if let Some(credentials) = changes.credentials {
        lines.push(gettext("Keep: {secret}").replace("{secret}", &credentials_text(credentials, kind)));
        lines.push(gettext("What its connections remember for it now is forgotten."));
    }
    if !changes.links.is_empty() {
        lines.push(gettext("Offer to open: {pages}").replace("{pages}", &changes.links.join(", ")));
    }
    lines
}

/// What an account service keeps when Kontofux sends it nothing: said when
/// setting it up, switching it off and forgetting it.
pub fn service_note(revoke: Option<&str>) -> String {
    let note = gettext(
        "The service keeps the consent you gave it, may go on fetching your data from your bank and bills you by its own rules, also while the plugin is off.",
    );
    match revoke {
        Some(revoke) => format!("{note} {}", gettext("Revoke it there: {address}").replace("{address}", revoke)),
        None => format!("{note} {}", gettext("Revoke it on the service's website.")),
    }
}

fn bullets(lines: &[String]) -> String {
    lines.iter().map(|line| format!("• {line}")).collect::<Vec<_>>().join("\n")
}

/// The question before approving `plugin` in `state` (`None` if it can't
/// be approved): who signed it and what it may do, or what an update adds.
pub fn consent_question(plugin: &VerifiedPlugin, state: &ApprovalState) -> Option<Question> {
    if !approvable(state) {
        return None;
    }
    let manifest = &plugin.manifest;
    let permissions = &manifest.permissions;
    let name = &manifest.name;
    let mut sections = vec![gettext("“{name}” {version}, {kind}, signed by: {signer}.")
        .replace("{name}", name)
        .replace("{version}", &manifest.version.to_string())
        .replace("{kind}", &kind_label(permissions.kind))
        .replace("{signer}", &trust_label(&plugin.trust))];
    if let Some(signer) = verified_signer_text(plugin) {
        sections.push(signer);
    }
    let heading = match state {
        ApprovalState::NewPermissions(changes) => {
            sections.push(format!(
                "{}\n{}",
                gettext("This update asks for more. It may also:"),
                bullets(&change_lines(changes, permissions.kind))
            ));
            gettext("Allow More for “{name}”?")
        }
        _ => {
            match state {
                ApprovalState::Older { highest } => sections.push(
                    gettext("This is an older version than the one you approved ({version}).")
                        .replace("{version}", &highest.to_string()),
                ),
                ApprovalState::SameVersionChanged => sections.push(gettext(
                    "This file has the version you approved, but other content. Approve it only if you expect a changed plugin.",
                )),
                _ => {}
            }
            sections.push(format!("{}\n{}", gettext("It may:"), bullets(&permission_lines(permissions))));
            gettext("Approve “{name}”?")
        }
    }
    .replace("{name}", name);
    sections.push(
        gettext("Licence {license} · Source {source}")
            .replace("{license}", &manifest.about.license)
            .replace("{source}", &manifest.about.source),
    );
    if permissions.kind == PluginKind::Aggregator {
        sections.push(service_note(permissions.links.revoke.as_deref()));
    }
    Some(Question {
        message: UserMessage::alert(heading, sections.join("\n\n")),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Approve"),
        destructive: false,
    })
}

/// The question before switching off `item`, if it needs one: an account
/// service with connections, which keeps their consent.
pub fn disable_question(item: &PluginItem) -> Option<Question> {
    if !item.aggregator || item.connections.is_empty() {
        return None;
    }
    let body = format!(
        "{}\n\n{}",
        gettext("Kontofux sends nothing to it any more and its connections aren't updated. Nothing is removed."),
        service_note(item.revoke.as_deref())
    );
    Some(Question {
        message: UserMessage::alert(gettext("Turn Off “{name}”?").replace("{name}", &item.title), body),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Turn Off"),
        destructive: false,
    })
}

/// The question before forgetting `item`.
pub fn forget_question(item: &PluginItem) -> Question {
    let count = u32::try_from(item.connections.len()).unwrap_or(u32::MAX);
    let mut body = if count == 0 {
        gettext("Its approval is removed. To use it again, approve it again.")
    } else {
        ngettext(
            "Its approval and what its {n} connection keeps for it (its sign-in data and remembered secret) are removed. The connection, its accounts and transactions stay; set it up again to use it.",
            "Its approval and what its {n} connections keep for it (their sign-in data and remembered secrets) are removed. The connections, their accounts and transactions stay; set them up again to use them.",
            count,
        )
        .replace("{n}", &count.to_string())
    };
    if item.aggregator {
        body = format!("{body}\n\n{}", service_note(item.revoke.as_deref()));
    }
    Question {
        message: UserMessage::alert(gettext("Forget “{name}”?").replace("{name}", &item.title), body),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Forget"),
        destructive: true,
    }
}

/// The question before removing the bundle file `file_name`.
pub fn remove_question(file_name: &str, connections: usize) -> Question {
    let stays = if connections == 0 {
        gettext("Its approval stays. Install it again to use it.")
    } else {
        gettext("Its approval and its connections stay, with their accounts and transactions; they are updated again once it is installed again.")
    };
    Question {
        message: UserMessage::alert(gettext("Remove “{file}”?").replace("{file}", file_name), stays),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Remove"),
        destructive: true,
    }
}

/// What installing a bundle file came to, when nothing is left to ask
/// (an approvable plugin goes on with [`consent_question`]).
pub fn install_message(result: &Result<Installed, InstallError>) -> UserMessage {
    match result {
        Ok(Installed { listed: Listed::Untrusted { signer, key_id, .. }, .. }) => UserMessage::alert(
            gettext("Developer Not Trusted"),
            format!(
                "{}\n\n{}",
                gettext("The plugin is installed, but Kontofux uses it only once you trust its developer. Compare this fingerprint with the one the developer published, then add it under Trusted Developers:"),
                signer_text(signer, Some(key_id))
            ),
        ),
        Ok(Installed { already: true, .. }) => UserMessage::text(gettext("The plugin is installed already.")),
        Ok(_) => UserMessage::text(gettext("Plugin installed")),
        Err(error) => UserMessage::alert(gettext("Plugin Not Installed"), install_error_text(error)),
    }
}

fn install_error_text(error: &InstallError) -> String {
    match error {
        InstallError::NotAFile => gettext("The file can't be read as a plugin."),
        InstallError::Unusable(problem) => problem_text(problem),
        InstallError::Unsigned => gettext("The plugin is unsigned. Only signed plugins can be installed."),
        InstallError::NameTaken => gettext(
            "Another file of the same name is in the plugin folder. Remove it first; Kontofux never replaces a file.",
        ),
        InstallError::DirectoryNotUsable => gettext("The plugin folder can't be used: it is not a folder of its own."),
        InstallError::Io(_) => gettext("The plugin could not be saved."),
        InstallError::Locked => gettext("Unlock Kontofux to install plugins."),
    }
}

/// Why removing a bundle file failed.
pub fn remove_error_text(error: RemoveError) -> String {
    match error {
        RemoveError::NotUserInstalled => gettext("Only plugins you installed can be removed."),
        RemoveError::Io(_) => gettext("The plugin file could not be removed."),
    }
}

/// Why approving failed.
pub fn approval_error_text(error: ApprovalFailed) -> String {
    match error {
        ApprovalFailed::Refused(ApproveError::OtherSigner | ApproveError::OtherKind) => {
            gettext("Another plugin of the same name is approved. Forget it first.")
        }
        ApprovalFailed::Refused(ApproveError::Unsigned) => gettext("Unsigned plugins run only in development."),
        ApprovalFailed::Refused(ApproveError::Untrusted) | ApprovalFailed::TrustChanged => {
            gettext("Its developer is no longer trusted.")
        }
        ApprovalFailed::Locked => gettext("Unlock Kontofux to manage plugins."),
        ApprovalFailed::Running => busy_text(),
    }
}

/// Why a switch didn't change.
pub fn switch_error_text(error: SwitchError) -> String {
    match error {
        SwitchError::Locked => gettext("Unlock Kontofux to manage plugins."),
        SwitchError::NotApproved => gettext("The plugin is no longer approved."),
    }
}

/// Why forgetting a plugin or taking back a developer's trust was refused.
pub fn busy_text() -> String {
    gettext("A bank operation is running. Wait until it ends, or cancel it, and try again.")
}

/// Why a trusted developer wasn't changed.
pub fn key_error_text(error: KeyError) -> String {
    match error {
        KeyError::Running => busy_text(),
        KeyError::Locked => gettext("Unlock Kontofux to manage plugins."),
        KeyError::BadName => gettext("Enter a name of one line."),
    }
}

/// The question before no longer trusting the developer `name` (key
/// `signer`).
pub fn distrust_question(name: &str, signer: &SignerId) -> Question {
    let body = format!(
        "{}\n\n{}",
        gettext("Plugins signed with this key no longer run, and new ones can't be approved. Their approvals and connections stay; trusting the key again brings them back."),
        signer_text(signer, None)
    );
    Question {
        message: UserMessage::alert(gettext("No Longer Trust “{name}”?").replace("{name}", name), body),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Remove"),
        destructive: true,
    }
}

/// What the Trusted Developers dialog says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevelopersTexts {
    pub title: String,
    pub description: String,
    pub none: String,
    pub add_group: String,
    pub key: String,
    pub name: String,
    pub add: String,
    pub warning: String,
    pub bad_key: String,
    pub remove: String,
}

impl TrustedDevelopersTexts {
    pub fn new() -> Self {
        TrustedDevelopersTexts {
            title: gettext("Trusted Developers"),
            description: gettext(
                "Plugins signed by these developers can be approved. Plugins by the Kontofux project are always trusted.",
            ),
            none: gettext("You trust no other developers."),
            add_group: gettext("Add a Developer"),
            key: gettext("Fingerprint or Public Key"),
            name: gettext("Name"),
            add: gettext("_Add Developer"),
            warning: gettext(
                "A plugin can send the data of its connections to the hosts it lists. Trust only developers you know, and take the fingerprint from the developer themselves, not from the plugin file.",
            ),
            bad_key: gettext("Not a fingerprint (64 hexadecimal digits) or a minisign public key."),
            remove: gettext("Remove"),
        }
    }
}

impl Default for TrustedDevelopersTexts {
    fn default() -> Self {
        Self::new()
    }
}

/// A plugin connection's state, as the gate would decide it now for its
/// next update: `Ok` if it would run.
pub fn connection_status(
    database: &Database,
    connection: &BankConnection,
    installed: &[VerifiedPlugin],
    host: Option<&Path>,
    dev_mode: bool,
) -> Result<(), BankFailure> {
    let Some(login) = connection.kind.plugin() else { return Ok(()) };
    let reference =
        kontofux_banking::ConnectionRef { kind: connection.kind.clone(), backend_ref: connection.backend_ref.clone() };
    let request =
        kontofux_banking::Request::Setup(kontofux_banking::SetupRequest::RefreshAccounts { connection: reference });
    let target = PluginTarget { plugin: login.plugin.clone(), signer: login.signer };
    let roots = TrustRoots::built_in();
    let context = GateContext { host, dev_mode, database, installed, roots: &roots };
    gate(&request, &target, &context).map(|_| ())
}

/// A plugin connection's state in a few words (its connection list's
/// subtitle); `None` if it would run.
pub fn connection_status_text(status: &Result<(), BankFailure>) -> Option<String> {
    let Err(failure) = status else { return None };
    Some(match failure {
        BankFailure::NoPluginHost => gettext("Plugins not supported"),
        BankFailure::PluginsOff => gettext("Plugins not allowed"),
        BankFailure::PluginOff => gettext("Plugin turned off"),
        BankFailure::PluginMissing => gettext("Plugin not installed"),
        BankFailure::PluginNeedsApproval => gettext("Plugin needs approval"),
        BankFailure::PluginSignerChanged => gettext("Set up again"),
        BankFailure::DemoOnly => gettext("Development only"),
        _ => gettext("Can't be updated"),
    })
}

#[cfg(test)]
mod tests;
