/* bank_connections.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Bank Connections" shows of a stored connection and says (the
// GNOME app's `bank_connections` is the dialog): everything but its PIN,
// so no copy of a remembered PIN lives in the dialog; whether the PIN is
// remembered; and what removing a connection forgets.

use kontofux_banking::ConnectionRef;
use kontofux_core::plugin::PluginCredentials;
use kontofux_core::{BankConnection, ConnectionKind, PinStorage, Timestamp};

use crate::i18n::{gettext, ngettext};
use crate::message::{Question, UserMessage};

/// Whether a connection's PIN is remembered, without the PIN itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinStatus {
    Off,
    Pending,
    Stored,
}

impl From<&PinStorage> for PinStatus {
    fn from(storage: &PinStorage) -> Self {
        match storage {
            PinStorage::Off => PinStatus::Off,
            PinStorage::Pending => PinStatus::Pending,
            PinStorage::Stored(_) => PinStatus::Stored,
        }
    }
}

/// What the dialog shows of a stored connection: everything but its PIN,
/// so no copy of a remembered PIN lives in the dialog.
#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub id: u64,
    pub name: String,
    pub kind: ConnectionKind,
    pub backend_ref: Option<String>,
    pub last_sync: Option<Timestamp>,
    pub pin: PinStatus,
}

impl From<&BankConnection> for ConnectionInfo {
    fn from(connection: &BankConnection) -> Self {
        Self {
            id: connection.id,
            name: connection.name.clone(),
            kind: connection.kind.clone(),
            backend_ref: connection.backend_ref.clone(),
            last_sync: connection.last_sync,
            pin: PinStatus::from(&connection.pin),
        }
    }
}

/// What the "Remember PIN" switch's subtitle says about `status`.
pub fn pin_status_text(status: PinStatus) -> String {
    match status {
        PinStatus::Off => gettext("The PIN is asked for every time."),
        PinStatus::Pending => gettext("The next PIN your bank accepts is stored."),
        PinStatus::Stored => gettext("The PIN is stored in the encrypted database. Turn off to forget it."),
    }
}

/// What the details say about a connection's remembered secret: a FinTS
/// login's PIN, or a plugin login's password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretGroupTexts {
    pub title: String,
    pub description: String,
    /// The switch (with a mnemonic).
    pub remember: String,
}

/// The texts of the "Remember PIN" group, for a plugin's connection
/// (`plugin`) its password's.
pub fn secret_group_texts(plugin: bool) -> SecretGroupTexts {
    if plugin {
        SecretGroupTexts {
            title: gettext("Password"),
            description: gettext("A remembered password is only as safe as your database password."),
            remember: gettext("_Remember Password"),
        }
    } else {
        SecretGroupTexts {
            title: gettext("PIN"),
            description: gettext("A remembered PIN is only as safe as your database password. TANs are never stored."),
            remember: gettext("_Remember PIN"),
        }
    }
}

/// [`pin_status_text`] for a plugin's connection (`plugin`): its password.
pub fn secret_status_text(status: PinStatus, plugin: bool) -> String {
    if !plugin {
        return pin_status_text(status);
    }
    match status {
        PinStatus::Off => gettext("The password is asked for every time."),
        PinStatus::Pending => gettext("The next password that works is stored."),
        PinStatus::Stored => gettext("The password is stored in the encrypted database. Turn off to forget it."),
    }
}

/// What a connection's details offer for its secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretControl {
    /// "Remember PIN" (FinTS) or "Remember Password" (a plugin whose
    /// connections keep a password).
    Remember { plugin: bool },
    /// An account service's access credentials, entered in the setup:
    /// "Forget Credentials" while they are stored.
    Credentials { stored: bool },
    /// Nothing secret is kept (or its plugin isn't approved any more,
    /// which removed what it kept).
    Nothing,
}

/// What the details of a connection of `kind` offer for its secret;
/// `credentials` is what its plugin's approval declares (`None` without an
/// approval), `status` whether one is stored.
pub fn secret_control(
    kind: &ConnectionKind,
    credentials: Option<PluginCredentials>,
    status: PinStatus,
) -> SecretControl {
    match (kind, credentials) {
        (ConnectionKind::FinTsPinTan(_), _) => SecretControl::Remember { plugin: false },
        (ConnectionKind::Plugin(_), Some(PluginCredentials::Password)) => SecretControl::Remember { plugin: true },
        (ConnectionKind::Plugin(_), Some(PluginCredentials::CredentialBundle)) => {
            SecretControl::Credentials { stored: status == PinStatus::Stored }
        }
        (ConnectionKind::Plugin(_), Some(PluginCredentials::None) | None) => SecretControl::Nothing,
    }
}

/// Forgets the access credentials stored with the connection `id` (and
/// turns remembering off); whether anything changed. The connection, its
/// accounts and transactions stay.
pub fn forget_credentials(app: &crate::application::App, id: u64) -> bool {
    let forgotten = app.try_mutate(crate::change::Change::Hidden, |database| {
        match database.change_pin_storage(id, kontofux_core::PinChange::Forget) == Some(true) {
            true => Ok(()),
            false => Err(()),
        }
    });
    matches!(forgotten, Some(Ok(())))
}

/// What the details say about an account service's access credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialsTexts {
    pub title: String,
    /// Whether they are stored.
    pub status: String,
    pub forget: String,
    pub question: Question,
}

/// The texts of the access credentials of a connection (`stored` or not).
pub fn credentials_texts(stored: bool) -> CredentialsTexts {
    CredentialsTexts {
        title: gettext("Access Credentials"),
        status: if stored {
            gettext("Stored in the encrypted database and given to this connection's plugin only.")
        } else {
            gettext("Not stored. Set up the connection again to enter them.")
        },
        forget: gettext("_Forget Credentials…"),
        question: Question {
            message: UserMessage::alert(
                gettext("Forget the Access Credentials?"),
                gettext(
                    "They are deleted from the database. The connection, its accounts and transactions stay; to update them again, set up the connection again.",
                ),
            ),
            cancel: gettext("_Cancel"),
            confirm: gettext("_Forget"),
            destructive: true,
        },
    }
}

/// "Bank code · login name" for a connection; a plugin's id for a plugin
/// connection.
pub fn connection_subtitle(connection: &ConnectionInfo) -> String {
    match &connection.kind {
        ConnectionKind::FinTsPinTan(settings) => format!("{} · {}", settings.bank_code, settings.user_id),
        ConnectionKind::Plugin(login) => login.plugin.to_string(),
    }
}

pub fn connection_ref(connection: &ConnectionInfo) -> ConnectionRef {
    ConnectionRef { kind: connection.kind.clone(), backend_ref: connection.backend_ref.clone() }
}

/// How many orders the backend's record of `connection` still tracks that
/// the app hasn't settled: orders in doubt, accepted ones not taken note
/// of, bank orders Kontofux doesn't know. They go with the connection.
pub fn unsettled_orders(connection: &BankConnection) -> usize {
    connection.tracked_orders.iter().filter(|order| !connection.settled_orders.contains(&order.entry)).count()
}

/// The question before removing a connection with `unsettled` tracked
/// orders.
pub fn removal_text(unsettled: usize) -> String {
    let stays = gettext(
        "The linked accounts stay in Kontofux with all their transactions, but are no longer updated from the bank.",
    );
    if unsettled == 0 {
        return stays;
    }
    let count = u32::try_from(unsettled).unwrap_or(u32::MAX);
    let forgotten = ngettext(
        "Kontofux still keeps track of {n} order of this connection whose outcome isn't settled. Removing the connection forgets it: check it in Payment Orders and in your account first.",
        "Kontofux still keeps track of {n} orders of this connection whose outcome isn't settled. Removing the connection forgets them: check them in Payment Orders and in your account first.",
        count,
    )
    .replace("{n}", &count.to_string());
    format!("{stays}\n\n{forgotten}")
}

#[cfg(test)]
mod tests {
    use kontofux_core::{BackendId, FinTsPinTan, LoginSecret, Timestamp, TrackedOrder, TrackedStatus};

    use super::*;

    /// FinTS and password plugins remember a secret; an account service's
    /// credentials can only be forgotten (they are entered in the setup);
    /// a plugin keeping nothing, or no longer approved, offers nothing.
    #[test]
    fn what_the_details_offer_for_a_connection_s_secret() {
        use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
        let fints = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "erika".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let plugin = ConnectionKind::Plugin(PluginLogin {
            plugin: PluginId::new("example-service").unwrap(),
            signer: SignerId::from_bytes([1; 32]),
            settings: PluginSettings::default(),
        });
        let bundle = Some(PluginCredentials::CredentialBundle);

        assert_eq!(secret_control(&fints, None, PinStatus::Off), SecretControl::Remember { plugin: false });
        assert_eq!(
            secret_control(&plugin, Some(PluginCredentials::Password), PinStatus::Off),
            SecretControl::Remember { plugin: true }
        );
        assert_eq!(secret_control(&plugin, bundle, PinStatus::Stored), SecretControl::Credentials { stored: true });
        assert_eq!(secret_control(&plugin, bundle, PinStatus::Pending), SecretControl::Credentials { stored: false });
        assert_eq!(secret_control(&plugin, Some(PluginCredentials::None), PinStatus::Stored), SecretControl::Nothing);
        assert_eq!(secret_control(&plugin, None, PinStatus::Stored), SecretControl::Nothing);
        let texts = credentials_texts(true);
        assert!(texts.question.destructive);
        assert!(texts.question.message.body.contains("accounts and transactions stay"));
    }

    /// A plugin connection's secret is its password, never a PIN.
    #[test]
    fn a_plugin_connection_s_secret_is_a_password() {
        let plugin = secret_group_texts(true);
        assert_eq!((plugin.title.as_str(), plugin.remember.as_str()), ("Password", "_Remember Password"));
        assert!(!plugin.description.contains("PIN") && !plugin.description.contains("TAN"));
        for status in [PinStatus::Off, PinStatus::Pending, PinStatus::Stored] {
            assert!(!secret_status_text(status, true).contains("PIN"));
            assert_eq!(secret_status_text(status, false), pin_status_text(status));
        }
        assert_eq!(secret_group_texts(false).remember, "_Remember PIN");
    }

    /// Regression: removing a connection dropped its tracked orders
    /// (orders in doubt, bank orders Kontofux doesn't know) without a word.
    #[test]
    fn removing_a_connection_with_unsettled_orders_says_so() {
        let tracked = |entry: &str| TrackedOrder {
            entry: entry.into(),
            order_ref: None,
            status: TrackedStatus::InDoubt(kontofux_core::DoubtReason::NoAnswer),
            recorded_at: Timestamp(0),
        };
        let mut connection = BankConnection {
            id: 1,
            name: "Bank".into(),
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "erika".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend: BackendId::new("kontofux-fints").unwrap(),
            backend_ref: Some("3".into()),
            last_sync: None,
            pin: PinStorage::Off,
            tracked_orders: vec![tracked("1"), tracked("2")],
            settled_orders: vec!["2".into()],
            extras: kontofux_core::BankExtras::default(),
            services: None,
        };
        assert_eq!(unsettled_orders(&connection), 1, "a settled one is gone with the next request anyway");
        assert!(removal_text(1).contains("Payment Orders"));
        connection.tracked_orders.clear();
        assert_eq!(unsettled_orders(&connection), 0);
        assert!(!removal_text(0).contains("Payment Orders"));
    }

    #[test]
    fn every_pin_storage_has_its_own_status_and_none_shows_the_pin() {
        let stored = PinStorage::Stored(LoginSecret::new("98765".into()).unwrap());
        let texts = [&PinStorage::Off, &PinStorage::Pending, &stored].map(|storage| pin_status_text(storage.into()));
        assert!(texts.iter().all(|text| !text.contains("98765")));
        assert_ne!(texts[0], texts[1]);
        assert_ne!(texts[1], texts[2]);
        assert_ne!(texts[0], texts[2]);
    }

    #[test]
    fn connections_are_described_by_bank_code_and_login() {
        let connection = BankConnection {
            id: 1,
            name: "Example Bank".into(),
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "erika".into(),
                customer_id: None,
                tan_method: Some(kontofux_core::FinTsTanMethod { function: 942, name: None }),
                tan_medium: None,
            }),
            backend: BackendId::new("kontofux-fints").unwrap(),
            backend_ref: Some("3".into()),
            last_sync: None,
            pin: PinStorage::Off,
            tracked_orders: vec![],
            settled_orders: vec![],
            extras: kontofux_core::BankExtras::default(),
            services: None,
        };
        let info = ConnectionInfo::from(&connection);
        assert_eq!(connection_subtitle(&info), "12030000 · erika");
        assert_eq!(connection_ref(&info).backend_ref.as_deref(), Some("3"));
    }

    #[test]
    fn the_dialog_keeps_no_copy_of_a_remembered_pin() {
        let info = ConnectionInfo {
            id: 1,
            name: String::new(),
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "erika".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: None,
            last_sync: None,
            pin: PinStatus::from(&PinStorage::Stored(LoginSecret::new("98765".into()).unwrap())),
        };
        assert_eq!(info.pin, PinStatus::Stored);
        assert!(!format!("{info:?}").contains("98765"));
    }
}
