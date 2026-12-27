/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::path::PathBuf;

use kontofux_core::plugin::{PluginLogin, PluginSettings, PluginVersion};
use kontofux_core::{BankAccount, ConnectionKind, Currency, Date, LinkDecision, Money, Transaction};

use super::*;
use crate::plugins::approve;
use crate::plugins::catalog::tests::verified;
use crate::plugins::signature::Signer;

fn signer(byte: u8) -> Signer {
    Signer::Key { signer: SignerId::from_bytes([byte; 32]), key_id: [byte; 8] }
}

fn developer() -> Trust {
    Trust::Developer("Erika".into())
}

fn user_dir() -> PathBuf {
    PathBuf::from("/plugins")
}

fn listed(plugins: &[&VerifiedPlugin]) -> Vec<Listed> {
    plugins.iter().map(|plugin| Listed::Plugin(Box::new((*plugin).clone()))).collect()
}

/// A connection of `plugin` (signed by `signer`) with an account and a
/// transaction; the account's id.
fn add_connection(database: &mut Database, plugin: &VerifiedPlugin) -> u64 {
    let login = PluginLogin {
        plugin: plugin.manifest.id.clone(),
        signer: plugin.signer.id(),
        settings: PluginSettings::default(),
    };
    let backend = login.plugin.backend_id();
    let connection =
        database.add_bank_connection("Card".into(), ConnectionKind::Plugin(login), backend, Some("p1.a".into()));
    let card = BankAccount {
        backend_ref: Some("card-1".into()),
        name: Some("Card".into()),
        currency: Some(Currency::EUR),
        account_type: Some(AccountType::CreditCard),
        ..BankAccount::default()
    };
    let decision = LinkDecision::Create { group: "Cards".into(), name: "Card".into() };
    database.link_bank_accounts(connection, &[(card, decision)]).unwrap();
    let account = database.account_links.iter().find(|link| link.connection_id == connection).unwrap().account_id;
    let transaction = Transaction {
        booking_date: Date::new(2026, 12, 1).unwrap(),
        amount: Money::from_minor(-1234, Currency::EUR),
        ..Transaction::default()
    };
    database.add_transaction(account, transaction).unwrap();
    account
}

#[test]
fn an_approved_plugin_shows_its_switch_details_and_connections() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), developer());
    approve(&mut database, &plugin, false).unwrap();
    add_connection(&mut database, &plugin);

    let list = plugin_list(&database, &listed(&[&plugin]), &user_dir());

    let [item] = &list.plugins[..] else { panic!("{list:?}") };
    assert_eq!(item.title, "Example Card");
    assert_eq!(item.subtitle, "1.0.0 · Website · Trusted developer “Erika”");
    assert_eq!((item.enabled, item.status.as_deref(), item.review.is_none()), (Some(true), None, true));
    assert_eq!(item.connections, ["Card"]);
    assert_eq!(item.removable.as_deref(), Some(plugin.path.as_path()));
    assert!(item.forgettable && !item.aggregator);
    let row = |title: &str| item.details.iter().find(|(t, _)| t == title).map(|(_, value)| value.as_str());
    assert_eq!(row("Sends Data To"), Some("api.example.com"));
    assert_eq!(row("Sign-in Pages"), Some("login.example.com"));
    assert!(row("Signer").unwrap().ends_with("key id 0101010101010101 (unverified)"), "{:?}", row("Signer"));
    assert!(row("Signer").unwrap().starts_with("Fingerprint 0101 0101"));
    assert!(list.files.is_empty());
}

#[test]
fn a_new_bundle_is_offered_for_review_and_a_system_one_is_not_removable() {
    let database = Database::default();
    let mut plugin = verified("example-card", "1.0.0", signer(1), developer());
    plugin.path = PathBuf::from("/usr/lib/kontofux/plugins/example-card.kfxplugin");

    let list = plugin_list(&database, &listed(&[&plugin]), &user_dir());

    let item = &list.plugins[0];
    assert_eq!(item.status.as_deref(), Some("Not approved yet."));
    assert_eq!(item.review.as_ref().map(|(_, state)| state), Some(&ApprovalState::New));
    assert_eq!((item.enabled, item.removable.as_ref(), item.forgettable), (None, None, false));
}

#[test]
fn an_approved_plugin_without_its_bundle_is_not_installed_and_keeps_its_connections() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), developer());
    approve(&mut database, &plugin, false).unwrap();
    add_connection(&mut database, &plugin);

    let list = plugin_list(&database, &[], &user_dir());

    let item = &list.plugins[0];
    assert_eq!(item.title, "example-card");
    assert!(item.status.as_deref().unwrap().starts_with("Not installed."));
    assert_eq!((item.enabled, item.forgettable, item.connections.len()), (Some(true), true, 1));
}

/// An approved plugin whose developer is no longer trusted says so, not
/// that it is missing.
#[test]
fn an_approved_plugin_of_a_distrusted_developer_says_so() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), developer());
    approve(&mut database, &plugin, false).unwrap();
    let listed = vec![Listed::Untrusted {
        path: plugin.path.clone(),
        file_name: plugin.file_name.clone(),
        signer: plugin.signer.id(),
        key_id: [1; 8],
    }];

    let list = plugin_list(&database, &listed, &user_dir());

    assert!(list.plugins[0].status.as_deref().unwrap().starts_with("Its developer is no longer trusted"));
    assert_eq!(list.files.len(), 1);
}

/// One entry per plugin: the approved bundle; another version of it is
/// listed as a file, approvable where its state allows.
#[test]
fn other_versions_are_listed_as_files() {
    let mut database = Database::default();
    let approved = verified("example-card", "1.0.0", signer(1), developer());
    approve(&mut database, &approved, false).unwrap();
    let mut older = verified("example-card", "0.9.0", signer(1), developer());
    older.path = PathBuf::from("/plugins/example-card-0.9.0.kfxplugin");
    let other_signer = verified("example-card", "2.0.0", signer(2), developer());

    let list = plugin_list(&database, &listed(&[&older, &approved, &other_signer]), &user_dir());

    assert_eq!(list.plugins.len(), 1);
    assert_eq!(list.plugins[0].subtitle.split(" · ").next(), Some("1.0.0"));
    assert_eq!(list.files.len(), 2);
    let older_file = list.files.iter().find(|file| file.title == "example-card-0.9.0.kfxplugin").unwrap();
    assert!(older_file.subtitle.contains("older version than the one you approved (1.0.0)"), "{}", older_file.subtitle);
    assert!(matches!(older_file.review, Some((_, ApprovalState::Older { .. }))));
    let conflict = list.files.iter().find(|file| file.title == "example-card-2.0.0.kfxplugin").unwrap();
    assert!(conflict.subtitle.contains("Conflicts with the approved plugin"), "{}", conflict.subtitle);
    assert!(conflict.review.is_none(), "a conflict can't be approved");
}

/// A stranger's bundle shows only its file name and its signer's
/// fingerprint, the key id marked as unverified.
#[test]
fn an_untrusted_bundle_shows_its_fingerprint_and_unverified_key_id() {
    let signer = SignerId::from_bytes([0xab; 32]);
    let listed = vec![
        Listed::Untrusted {
            path: PathBuf::from("/plugins/stranger.kfxplugin"),
            file_name: "stranger.kfxplugin".into(),
            signer,
            key_id: [0x12; 8],
        },
        Listed::Unusable {
            path: PathBuf::from("/elsewhere/broken.kfxplugin"),
            file_name: "broken.kfxplugin".into(),
            problem: Problem::NeedsKontofux(PluginVersion { major: 9, minor: 0, patch: 0 }),
        },
    ];

    let list = plugin_list(&Database::default(), &listed, &user_dir());

    assert!(list.plugins.is_empty());
    let stranger = &list.files[0];
    assert_eq!(stranger.title, "stranger.kfxplugin");
    let signer_text = stranger.signer.as_deref().unwrap();
    assert!(signer_text.starts_with("Fingerprint abab abab"), "{signer_text}");
    assert!(signer_text.ends_with("key id 1212121212121212 (unverified)"), "{signer_text}");
    assert_eq!(stranger.removable.as_deref(), Some(Path::new("/plugins/stranger.kfxplugin")));
    assert_eq!(list.files[1].subtitle, "It needs Kontofux 9.0.0 or newer.");
    assert_eq!(list.files[1].removable, None);
}

#[test]
fn the_consent_lists_what_a_new_plugin_may_do_and_what_an_update_adds() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), developer());

    let question = consent_question(&plugin, &ApprovalState::New).unwrap();
    assert_eq!(question.message.heading.as_deref(), Some("Approve “Example Card”?"));
    let body = &question.message.body;
    assert!(body.contains("• Send the data of its connections to: api.example.com"), "{body}");
    assert!(body.contains("• Show these sign-in pages: login.example.com"), "{body}");
    assert!(body.contains("(unverified)") && body.contains("Trusted developer “Erika”"), "{body}");
    assert!(!question.destructive);

    approve(&mut database, &plugin, false).unwrap();
    let mut update = verified("example-card", "1.1.0", signer(1), developer());
    update.manifest.permissions.hosts.push("tracker.example.com".into());
    let state = approval_state(&database, &update);
    let question = consent_question(&update, &state).unwrap();
    assert_eq!(question.message.heading.as_deref(), Some("Allow More for “Example Card”?"));
    assert!(question.message.body.contains("• Send data to: tracker.example.com"), "{}", question.message.body);
    assert!(!question.message.body.contains("api.example.com"), "only what it adds");

    let older = verified("example-card", "0.9.0", signer(1), developer());
    let question = consent_question(&older, &approval_state(&database, &older)).unwrap();
    assert!(question.message.body.contains("older version than the one you approved (1.0.0)"));

    for refused in [ApprovalState::Approved, ApprovalState::Conflict { approved: SignerId::from_bytes([2; 32]) }] {
        assert_eq!(consent_question(&plugin, &refused), None);
    }
}

/// An account service's consent, switch-off and Forget say what the
/// service keeps and where to revoke it.
#[test]
fn an_account_service_says_what_its_service_keeps() {
    let mut item = PluginItem {
        id: PluginId::new("example-service").unwrap(),
        title: "Example Service".into(),
        subtitle: String::new(),
        status: None,
        enabled: Some(true),
        review: None,
        details: vec![],
        connections: vec!["Giro".into(), "Savings".into()],
        removable: None,
        forgettable: true,
        aggregator: true,
        revoke: Some("https://app.example.org/connections".into()),
    };

    let disable = disable_question(&item).unwrap();
    assert!(disable.message.body.contains("Revoke it there: https://app.example.org/connections"));
    let forget = forget_question(&item);
    assert!(forget.destructive);
    assert!(forget.message.body.contains("its 2 connections"), "{}", forget.message.body);
    assert!(forget.message.body.contains("accounts and transactions stay"));
    assert!(forget.message.body.contains("keeps the consent you gave it"));

    item.aggregator = false;
    assert_eq!(disable_question(&item), None, "a website plugin is turned off without asking");
}

/// The connection list says why a plugin connection wouldn't update, as
/// the gate decides it; nothing about it is changed.
#[test]
fn a_plugin_connection_s_status_is_the_gate_s_verdict() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), Trust::Project);
    approve(&mut database, &plugin, false).unwrap();
    database.set_plugins_allowed(true);
    add_connection(&mut database, &plugin);
    let connection = database.bank_connections[0].clone();
    let host = Some(Path::new("/usr/libexec/kontofux-plugin-host"));
    let status = |database: &Database, installed: &[VerifiedPlugin], host| {
        connection_status_text(&connection_status(database, &connection, installed, host, false))
    };
    let installed = [plugin.clone()];

    // Its signer isn't the project key built into this build: a plugin
    // that claims project trust with another key can't run here, which the
    // gate says as needing approval.
    assert_eq!(status(&database, &installed, host).as_deref(), Some("Plugin needs approval"));
    assert_eq!(status(&database, &[], host).as_deref(), Some("Plugin not installed"));
    assert_eq!(status(&database, &installed, None).as_deref(), Some("Plugins not supported"));
    database.set_plugin_enabled(&plugin.manifest.id, false);
    assert_eq!(status(&database, &installed, host).as_deref(), Some("Plugin turned off"));
    database.set_plugins_allowed(false);
    assert_eq!(status(&database, &installed, host).as_deref(), Some("Plugins not allowed"));
}

/// Forgetting a plugin, or removing its file, never breaks the database:
/// its connection, accounts and transactions stay readable, and the
/// connection says what it needs.
#[test]
fn a_forgotten_or_removed_plugin_leaves_its_accounts_and_transactions() {
    let mut database = Database::default();
    let plugin = verified("example-card", "1.0.0", signer(1), developer());
    approve(&mut database, &plugin, false).unwrap();
    database.set_plugins_allowed(true);
    let account = add_connection(&mut database, &plugin);
    let transactions = database.transactions_newest_first(Some(&[account])).len();
    let connection = database.bank_connections[0].clone();
    let host = Some(Path::new("/usr/libexec/kontofux-plugin-host"));

    // The file removed: nothing in the database changes.
    let before = database.clone();
    let removed = connection_status(&database, &connection, &[], host, false);
    assert_eq!(removed, Err(BankFailure::PluginMissing));
    assert_eq!(database, before);

    database.forget_plugin(&plugin.manifest.id);
    assert_eq!(database.bank_connections.len(), 1);
    assert!(database.account(account).is_some());
    assert_eq!(database.transactions_newest_first(Some(&[account])).len(), transactions);
    assert!(database.account_links.iter().any(|link| link.account_id == account));
    let status = connection_status(&database, &database.bank_connections[0], &[plugin], host, false);
    assert_eq!(status, Err(BankFailure::PluginNeedsApproval));
    let list = plugin_list(&database, &[], &user_dir());
    assert!(list.plugins.is_empty(), "nothing of the forgotten plugin is listed");
}
