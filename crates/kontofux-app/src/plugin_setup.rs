/* plugin_setup.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Setting up a connection through a plugin, the same in every app (the
// GNOME app's `bank_setup` assistant shows it): which plugins "Add
// Connection" offers, the settings form from the plugin's manifest, the
// secret its connections keep, and the rules that keep a secret from
// outliving what it was entered for.
//
// The setup keeps the secret the user entered (or wants remembered) in
// memory between its steps. It belongs to the plugin's approval as it was
// when the setup started: should the approval go (Forget), its signer
// change, or its kind of secret change (an approved update), the secret is
// dropped before the next step and never stored with the connection.

use std::io::Read;
use std::path::{Path, PathBuf};

use kontofux_core::plugin::{PluginCredentials, PluginKind, PluginLogin, PluginSetting, PluginSettings};
use kontofux_core::{ConnectionKind, Database, LoginSecret, PinStorage};
use zeroize::Zeroizing;

use crate::i18n::gettext;
use crate::plugins::manifest::SettingKind;
use crate::plugins::{approval_state, ApprovalState, Listed, Trust, TrustRoots, VerifiedPlugin};

/// The plugins "Add Connection" offers besides FinTS: "Allow Plugins" on,
/// each approved, switched on, installed as approved and still trusted.
pub fn setup_choices(database: &Database, listed: &[Listed], dev_mode: bool) -> Vec<VerifiedPlugin> {
    let registry = database.plugins();
    if !registry.allowed() {
        return Vec::new();
    }
    let roots = TrustRoots::built_in();
    let mut choices: Vec<VerifiedPlugin> = listed
        .iter()
        .filter_map(|listed| match listed {
            Listed::Plugin(plugin) => Some(plugin.as_ref()),
            _ => None,
        })
        .filter(|plugin| registry.approval(&plugin.manifest.id).is_some_and(|approval| approval.enabled))
        .filter(|plugin| approval_state(database, plugin) == ApprovalState::Approved)
        .filter(|plugin| match roots.trust(&plugin.signer, registry) {
            Trust::Project | Trust::Developer(_) => true,
            Trust::Unsigned => dev_mode,
            Trust::Untrusted => false,
        })
        .cloned()
        .collect();
    choices.sort_by_key(|plugin| plugin.manifest.name.to_lowercase());
    choices
}

/// Why the settings form isn't complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsProblem {
    /// The field with this key must be filled in.
    Missing(String),
    /// The value of the field with this key is too long or has control
    /// characters.
    Invalid(String),
}

/// The settings of a plugin connection from the form's `values` (by key,
/// in the manifest's order of `plugin`'s settings), trimmed.
pub fn settings_of(plugin: &VerifiedPlugin, values: &[(String, String)]) -> Result<PluginSettings, SettingsProblem> {
    let mut settings = Vec::new();
    for field in &plugin.manifest.settings {
        let value = values.iter().find(|(key, _)| *key == field.key).map_or("", |(_, value)| value.trim());
        if value.is_empty() {
            if field.required {
                return Err(SettingsProblem::Missing(field.key.clone()));
            }
            continue;
        }
        let setting = PluginSetting { key: field.key.clone(), value: value.to_owned() };
        if PluginSettings::new([setting.clone()]).is_err() {
            return Err(SettingsProblem::Invalid(field.key.clone()));
        }
        settings.push(setting);
    }
    PluginSettings::new(settings).map_err(|_| SettingsProblem::Invalid(String::new()))
}

/// The login of a new connection through `plugin` with `settings`.
pub fn login_of(plugin: &VerifiedPlugin, settings: PluginSettings) -> PluginLogin {
    PluginLogin { plugin: plugin.manifest.id.clone(), signer: plugin.signer.id(), settings }
}

/// What the setup keeps of the secret, as the plugin's approval in
/// `database` is now: `storage` as it is while the approval of `kind`'s
/// plugin and signer exists with the secret `credentials` it had when the
/// setup started; else without its stored secret (the wish to remember
/// stays). A FinTS login keeps its storage.
pub fn keep_setup_secret(
    database: &Database,
    kind: &ConnectionKind,
    credentials: PluginCredentials,
    storage: PinStorage,
) -> PinStorage {
    let Some(login) = kind.plugin() else { return storage };
    let same = database
        .plugins()
        .approval(&login.plugin)
        .is_some_and(|approval| approval.signer == login.signer && approval.permissions.credentials == credentials);
    match storage {
        PinStorage::Stored(_) if !same => PinStorage::Pending,
        storage => storage,
    }
}

/// Whether the plugin login `kind` (reference `login`), set up while its
/// approval had the secret `credentials`, may be stored as a connection
/// now: its approval is still the same signer's with that secret, and its
/// state is still there (a "Forget Plugin" meanwhile removed it).
pub fn may_finish(database: &Database, kind: &ConnectionKind, login: &str, credentials: PluginCredentials) -> bool {
    let Some(plugin_login) = kind.plugin() else { return true };
    let approved = database.plugins().approval(&plugin_login.plugin).is_some_and(|approval| {
        approval.signer == plugin_login.signer && approval.permissions.credentials == credentials
    });
    approved && database.backend_state(&plugin_login.plugin.backend_id(), login).is_some()
}

/// The storage of a new connection's secret: the credentials the user
/// entered (an account service's bundle: stored, it answers the plugin's
/// own prompt), or the wish to remember a password once it worked.
pub fn initial_storage(credentials: PluginCredentials, entered: Option<LoginSecret>, remember: bool) -> PinStorage {
    match (credentials, entered) {
        (PluginCredentials::CredentialBundle, Some(bundle)) => PinStorage::Stored(bundle),
        (PluginCredentials::Password, _) if remember => PinStorage::Pending,
        _ => PinStorage::Off,
    }
}

/// The credential bundle `text` the user entered, if it is one (not
/// empty, at most 8 KiB, no NUL); trimmed.
pub fn credential_bundle(text: &str) -> Option<LoginSecret> {
    let text = text.trim();
    kontofux_banking::prompt::credential_fits(text).then(|| LoginSecret::new(text.to_owned()).ok()).flatten()
}

/// Why a credential file wasn't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialFileError {
    /// Not a regular file (or unreadable).
    NotAFile,
    /// Larger than a credential bundle may be.
    TooLarge,
    /// Not text, or empty.
    NotText,
}

/// Reads the credential bundle in the file `path` (a regular file, never
/// through a symlink, at most 8 KiB of text). File I/O: on a worker.
pub fn read_credential_file(path: &Path) -> Result<LoginSecret, CredentialFileError> {
    let limit = kontofux_banking::validate::MAX_CREDENTIAL_LEN as u64;
    let file = kontofux_platform::files::open_regular_file(path).map_err(|_| CredentialFileError::NotAFile)?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(limit + 1).read_to_end(&mut bytes).map_err(|_| CredentialFileError::NotAFile)?;
    if bytes.len() as u64 > limit {
        return Err(CredentialFileError::TooLarge);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| CredentialFileError::NotText)?;
    credential_bundle(text).ok_or(CredentialFileError::NotText)
}

/// [`read_credential_file`] on a worker thread.
pub async fn read_credential_file_later(path: PathBuf) -> Result<LoginSecret, CredentialFileError> {
    crate::worker::run("plugin-credentials", move || read_credential_file(&path))
        .await
        .unwrap_or(Err(CredentialFileError::NotAFile))
}

/// What the setup pages say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSetupTexts {
    pub choice_title: String,
    pub choice_description: String,
    pub fints: String,
    pub fints_subtitle: String,
    pub settings_title: String,
    pub name: String,
    pub credentials: String,
    pub credentials_description: String,
    pub choose_file: String,
    pub remember_password: String,
    pub remember_password_subtitle: String,
    pub connecting: String,
    pub connecting_description: String,
    pub plugin: String,
    pub credentials_bad: String,
    /// The plugin was forgotten or changed during the setup.
    pub changed: String,
    pub connect: String,
}

impl PluginSetupTexts {
    pub fn new() -> Self {
        PluginSetupTexts {
            choice_title: gettext("Connect"),
            choice_description: gettext("How Kontofux reaches your accounts."),
            fints: gettext("Online Banking (FinTS)"),
            fints_subtitle: gettext("Directly with your bank, with your online banking login"),
            settings_title: gettext("Sign-in Details"),
            name: gettext("Connection Name"),
            credentials: gettext("Access Credentials"),
            credentials_description: gettext(
                "Paste the credentials the service gave you, or read them from their file. They are kept in your encrypted database and given to this plugin only.",
            ),
            choose_file: gettext("Read From File…"),
            remember_password: gettext("_Remember Password"),
            remember_password_subtitle: gettext(
                "Kept in your encrypted database once it worked, and filled in for you next time.",
            ),
            connecting: gettext("Connecting…"),
            connecting_description: gettext("The service may ask you to confirm."),
            plugin: gettext("Plugin"),
            credentials_bad: gettext("Not credentials Kontofux can keep (empty, too long, or not text)."),
            changed: gettext(
                "The plugin was changed or forgotten while the connection was set up. Set up the connection again.",
            ),
            connect: gettext("_Connect"),
        }
    }
}

impl Default for PluginSetupTexts {
    fn default() -> Self {
        Self::new()
    }
}

/// A plugin's row in the choice: its name and what it is.
pub fn choice_subtitle(plugin: &VerifiedPlugin) -> String {
    let kind = crate::plugins_page::kind_label(plugin.manifest.permissions.kind);
    format!("{} · {kind}", crate::plugins_page::trust_label(&plugin.trust))
}

/// The title of a settings field: the plugin's own label (untranslated),
/// or for its user name, Kontofux's.
pub fn setting_title(kind: SettingKind, label: &str) -> String {
    match kind {
        SettingKind::UserName if label.trim().is_empty() => gettext("User Name"),
        _ => label.to_owned(),
    }
}

/// What the summary calls the connection's secret, if it keeps one.
pub fn secret_title(credentials: PluginCredentials) -> Option<String> {
    match credentials {
        PluginCredentials::None => None,
        PluginCredentials::Password => Some(gettext("Password")),
        PluginCredentials::CredentialBundle => Some(gettext("Access Credentials")),
    }
}

/// Whether the settings page offers remembering a password (the plugin's
/// connections keep one), or asks for credentials.
pub fn asks_for_credentials(plugin: &VerifiedPlugin) -> bool {
    plugin.manifest.permissions.credentials == PluginCredentials::CredentialBundle
}

/// Whether the settings page offers "Remember Password".
pub fn offers_remember(plugin: &VerifiedPlugin) -> bool {
    plugin.manifest.permissions.credentials == PluginCredentials::Password
}

/// Whether the plugin is an account service (whose setup says what the
/// service keeps).
pub fn is_service(plugin: &VerifiedPlugin) -> bool {
    plugin.manifest.permissions.kind == PluginKind::Aggregator
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::approve;
    use crate::plugins::catalog::tests::verified;
    use crate::plugins::signature::Signer;
    use kontofux_core::plugin::SignerId;

    fn signer(byte: u8) -> Signer {
        Signer::Key { signer: SignerId::from_bytes([byte; 32]), key_id: [byte; 8] }
    }

    fn plugin() -> VerifiedPlugin {
        verified("example-card", "1.0.0", signer(1), Trust::Developer("Erika".into()))
    }

    fn secret() -> PinStorage {
        PinStorage::Stored(LoginSecret::new("api-key".into()).unwrap())
    }

    #[test]
    fn only_approved_enabled_installed_plugins_are_offered() {
        let mut database = Database::default();
        let approved = plugin();
        approve(&mut database, &approved, false).unwrap();
        let new = verified("other-card", "1.0.0", signer(1), Trust::Developer("Erika".into()));
        let listed = vec![Listed::Plugin(Box::new(approved.clone())), Listed::Plugin(Box::new(new))];

        assert!(setup_choices(&database, &listed, false).is_empty(), "plugins not allowed");
        database.set_plugins_allowed(true);
        assert!(setup_choices(&database, &listed, false).is_empty(), "its developer isn't trusted");
        database
            .trust_signer(kontofux_core::TrustedKey { signer: SignerId::from_bytes([1; 32]), name: "Erika".into() });
        assert_eq!(setup_choices(&database, &listed, false), vec![approved.clone()]);
        database.set_plugin_enabled(&approved.manifest.id, false);
        assert!(setup_choices(&database, &listed, false).is_empty(), "switched off");
        database.set_plugin_enabled(&approved.manifest.id, true);
        database.distrust_signer(&SignerId::from_bytes([1; 32]));
        assert!(setup_choices(&database, &listed, false).is_empty(), "trust taken back");
    }

    #[test]
    fn the_settings_need_every_required_field_and_valid_values() {
        let plugin = plugin();
        let values = |user: &str| vec![("user".to_owned(), user.to_owned())];

        let settings = settings_of(&plugin, &values("  erika  ")).unwrap();
        assert_eq!(settings.get("user"), Some("erika"));
        assert_eq!(settings_of(&plugin, &values(" ")), Err(SettingsProblem::Missing("user".into())));
        assert_eq!(settings_of(&plugin, &values("a\u{200b}b")), Err(SettingsProblem::Invalid("user".into())));
        assert_eq!(settings_of(&plugin, &values(&"x".repeat(300))), Err(SettingsProblem::Invalid("user".into())));
        let login = login_of(&plugin, settings);
        assert_eq!((login.plugin.as_str(), login.signer), ("example-card", plugin.signer.id()));
    }

    /// The setup's secret in memory doesn't outlive what it was entered
    /// for: forgotten, another signer's or another kind of secret, it is
    /// dropped (the wish to remember stays).
    #[test]
    fn the_setup_s_secret_is_dropped_when_the_approval_changes() {
        let mut database = Database::default();
        let plugin = plugin();
        approve(&mut database, &plugin, false).unwrap();
        let kind = ConnectionKind::Plugin(login_of(&plugin, PluginSettings::default()));
        let keep = |database: &Database| keep_setup_secret(database, &kind, PluginCredentials::Password, secret());

        assert_eq!(keep(&database), secret());
        let mut changed = plugin.clone();
        changed.manifest.permissions.credentials = PluginCredentials::None;
        changed.manifest.version = kontofux_core::plugin::PluginVersion { major: 1, minor: 1, patch: 0 };
        changed.manifest_hash = [7; 32];
        approve(&mut database, &changed, false).unwrap();
        assert_eq!(keep(&database), PinStorage::Pending);

        let mut forgotten = Database::default();
        approve(&mut forgotten, &plugin, false).unwrap();
        forgotten.forget_plugin(&plugin.manifest.id);
        assert_eq!(keep(&forgotten), PinStorage::Pending);
        assert_eq!(keep_setup_secret(&forgotten, &kind, PluginCredentials::Password, PinStorage::Off), PinStorage::Off);

        let fints = ConnectionKind::FinTsPinTan(kontofux_core::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        assert_eq!(keep_setup_secret(&forgotten, &fints, PluginCredentials::None, secret()), secret());
    }

    #[test]
    fn a_setup_is_stored_only_while_its_approval_and_state_are_there() {
        let mut database = Database::default();
        let plugin = plugin();
        approve(&mut database, &plugin, false).unwrap();
        let kind = ConnectionKind::Plugin(login_of(&plugin, PluginSettings::default()));
        let backend = plugin.manifest.id.backend_id();
        assert!(!may_finish(&database, &kind, "p1.a", PluginCredentials::Password), "no state yet");
        database.set_backend_state(kontofux_core::BackendState {
            backend,
            login: "p1.a".into(),
            format: 1,
            data: vec![1],
            captured_at: kontofux_core::Timestamp(0),
        });

        assert!(may_finish(&database, &kind, "p1.a", PluginCredentials::Password));
        assert!(!may_finish(&database, &kind, "p1.a", PluginCredentials::CredentialBundle), "another secret");
        database.forget_plugin(&plugin.manifest.id);
        assert!(!may_finish(&database, &kind, "p1.a", PluginCredentials::Password), "forgotten");
    }

    #[test]
    fn credentials_are_bounded_text() {
        assert!(credential_bundle("  key  ").is_some_and(|bundle| bundle.expose() == "key"));
        assert!(credential_bundle("   ").is_none());
        assert!(credential_bundle("a\0b").is_none());
        assert!(credential_bundle(&"k".repeat(8 * 1024 + 1)).is_none());
        let bundle = credential_bundle("key");
        let storage = initial_storage(PluginCredentials::CredentialBundle, bundle, false);
        assert!(matches!(storage, PinStorage::Stored(_)));
        assert_eq!(initial_storage(PluginCredentials::Password, None, true), PinStorage::Pending);
        assert_eq!(initial_storage(PluginCredentials::Password, None, false), PinStorage::Off);
        assert_eq!(initial_storage(PluginCredentials::None, None, true), PinStorage::Off);
    }

    #[test]
    fn a_credential_file_is_read_bounded_and_never_through_a_symlink() {
        let dir = crate::plugins::test_bundles::TempDir::new("credential-file");
        let file = dir.join("key.txt");
        std::fs::write(&file, "  key-123\n").unwrap();
        assert_eq!(read_credential_file(&file).unwrap().expose(), "key-123");
        std::fs::write(&file, vec![b'k'; 8 * 1024 + 1]).unwrap();
        assert_eq!(read_credential_file(&file), Err(CredentialFileError::TooLarge));
        std::fs::write(&file, [0xff, 0xfe]).unwrap();
        assert_eq!(read_credential_file(&file), Err(CredentialFileError::NotText));
        assert_eq!(read_credential_file(dir.path()), Err(CredentialFileError::NotAFile));
        #[cfg(unix)]
        {
            std::fs::write(&file, "key").unwrap();
            let link = dir.join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(read_credential_file(&link), Err(CredentialFileError::NotAFile));
        }
    }
}
