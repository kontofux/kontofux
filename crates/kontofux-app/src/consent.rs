/* consent.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The consent behind a plugin connection to an account-information
//! service: the user grants the service access to their bank for a while
//! (mostly 180 days) and renews it only on the service's website.
//!
//! The plugin says when the consent ends soon; the app keeps the day on the
//! connection (`CONSENT_VALID_UNTIL`, see
//! [`kontofux_banking_app::finished::ConsentReport`]) and shows it from
//! [`NOTE_DAYS`] days before, on the connection and after a sync, with
//! "Renew Access" opening the page the approved manifest declares
//! (`links.renew`). An ended consent fails the sync of its accounts, with
//! the same offer.

use kontofux_core::extras::keys;
use kontofux_core::plugin::PluginKind;
use kontofux_core::{BankConnection, Database, Date};

use crate::dates::format_date;
use crate::i18n::gettext;

/// How many days before its end a consent's end is shown.
pub const NOTE_DAYS: i64 = 14;

/// What to tell about a connection's consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsentNote {
    /// Its last day.
    pub until: Date,
    /// It ended already.
    pub ended: bool,
}

/// The note on `connection`'s consent as of `today`: from [`NOTE_DAYS`]
/// days before its end on, if its plugin said when it ends.
pub fn note(connection: &BankConnection, today: Date) -> Option<ConsentNote> {
    let until = connection.extras.get(keys::CONSENT_VALID_UNTIL)?;
    (today >= until.add_days(-NOTE_DAYS)).then_some(ConsentNote { until, ended: until < today })
}

/// The note as a sentence, for the connection and the sync's report.
pub fn note_text(note: ConsentNote) -> String {
    let date = format_date(note.until);
    if note.ended {
        // Translators: {date} is a date.
        gettext(
            "Your access to the accounts through this service ended on {date}. Renew it on the service's website, then synchronize again.",
        )
        .replace("{date}", &date)
    } else {
        // Translators: {date} is a date.
        gettext(
            "Your access to the accounts through this service ends on {date}. Renew it on the service's website to keep them up to date.",
        )
        .replace("{date}", &date)
    }
}

/// The note in a few words, for the connection list.
pub fn short_text(note: ConsentNote) -> String {
    if note.ended {
        gettext("Access ended")
    } else {
        // Translators: {date} is a date.
        gettext("Access ends on {date}").replace("{date}", &format_date(note.until))
    }
}

/// The page where the user renews the consent behind `connection`: its
/// approved plugin's `renew` link, if the connection's plugin is an
/// account service approved for exactly its signer and declares one.
pub fn renew_link(database: &Database, connection: &BankConnection) -> Option<String> {
    let login = connection.kind.plugin()?;
    let approval = database.plugins().approval(&login.plugin)?;
    let fits = approval.signer == login.signer && approval.permissions.kind == PluginKind::Aggregator;
    approval.permissions.links.renew.clone().filter(|_| fits)
}

/// The label of the response or button that opens the renew page;
/// `connection` names it where several are offered at once.
pub fn renew_label(connection: Option<&str>) -> String {
    match connection {
        None => gettext("_Renew Access"),
        // Translators: {connection} is the name of a bank connection.
        Some(connection) => gettext("Renew Access for {connection}").replace("{connection}", connection),
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::plugin::{PluginCredentials, PluginId, PluginLogin, PluginSettings, PluginVersion, SignerId};
    use kontofux_core::{BackendId, ConnectionKind, PluginApproval, PluginLinks, PluginPermissions};

    use super::*;

    fn day(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn connection(until: Option<Date>, signer: SignerId) -> BankConnection {
        let login =
            PluginLogin { plugin: PluginId::new("service").unwrap(), signer, settings: PluginSettings::default() };
        let mut database = Database::default();
        let id = database.add_bank_connection(
            "Service".into(),
            ConnectionKind::Plugin(login),
            BackendId::new("plugin-service").unwrap(),
            Some("p1.x".into()),
        );
        let mut connection = database.bank_connection(id).unwrap().clone();
        if let Some(until) = until {
            let mut extras = connection.extras.edit();
            extras.put(keys::CONSENT_VALID_UNTIL, until);
            connection.extras = extras.build();
        }
        connection
    }

    #[test]
    fn the_end_shows_from_two_weeks_before() {
        let ends = connection(Some(day(12, 30)), SignerId::from_bytes([1; 32]));
        assert_eq!(note(&ends, day(12, 15)), None);
        assert_eq!(note(&ends, day(12, 16)), Some(ConsentNote { until: day(12, 30), ended: false }));
        assert_eq!(note(&ends, day(12, 30)), Some(ConsentNote { until: day(12, 30), ended: false }), "its last day");
        assert_eq!(note(&ends, day(12, 31)), Some(ConsentNote { until: day(12, 30), ended: true }));
        assert_eq!(note(&connection(None, SignerId::from_bytes([1; 32])), day(12, 31)), None, "never said");
    }

    #[test]
    fn the_texts_name_the_day() {
        let soon = ConsentNote { until: day(12, 30), ended: false };
        let ended = ConsentNote { ended: true, ..soon };
        for text in [note_text(soon), note_text(ended)] {
            assert!(text.contains(&format_date(day(12, 30))), "{text}");
        }
        assert_ne!(note_text(soon), note_text(ended));
        assert!(short_text(soon).contains(&format_date(day(12, 30))));
        assert_ne!(short_text(soon), short_text(ended));
        assert!(renew_label(Some("Service")).contains("Service"));
    }

    fn approved(database: &mut Database, kind: PluginKind, renew: Option<&str>) {
        let permissions = PluginPermissions {
            kind,
            hosts: vec!["service.example".into()],
            login_hosts: vec![],
            logins: vec![],
            links: PluginLinks {
                renew: renew.map(Into::into),
                revoke: None,
                help: Some("https://help.example".into()),
            },
            account_types: vec![],
            credentials: PluginCredentials::CredentialBundle,
        };
        let approval = PluginApproval {
            plugin: PluginId::new("service").unwrap(),
            signer: SignerId::from_bytes([1; 32]),
            enabled: true,
            bundle_hash: [0; 32],
            permissions,
            highest_version: PluginVersion { major: 1, minor: 0, patch: 0 },
        };
        database.record_plugin_approval(approval).unwrap();
    }

    #[test]
    fn the_renew_page_is_the_approved_plugin_s_own() {
        let mut database = Database::default();
        approved(&mut database, PluginKind::Aggregator, Some("https://service.example/renew"));
        let ours = connection(None, SignerId::from_bytes([1; 32]));
        assert_eq!(renew_link(&database, &ours).as_deref(), Some("https://service.example/renew"));
        let other_signer = connection(None, SignerId::from_bytes([2; 32]));
        assert_eq!(renew_link(&database, &other_signer), None);

        let mut none_declared = Database::default();
        approved(&mut none_declared, PluginKind::Aggregator, None);
        assert_eq!(renew_link(&none_declared, &ours), None, "never the help page instead");
        let mut website = Database::default();
        approved(&mut website, PluginKind::Website, Some("https://service.example/renew"));
        assert_eq!(renew_link(&website, &ours), None);
        assert_eq!(renew_link(&Database::default(), &ours), None, "not approved");
    }
}
