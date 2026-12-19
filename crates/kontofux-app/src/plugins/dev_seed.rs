/* dev_seed.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a database newly created in dev mode gets besides the demo data
//! (`kontofux_core::create_database`): "Allow Plugins" on, the installed
//! demo plugins approved (unsigned ones whose id starts with `demo-` only),
//! and the connection "Demo Card (plugin)" of the demo website plugin with
//! its card account. Nothing of it outside dev mode: a real database starts
//! with plugins off and nothing approved.

use kontofux_core::plugin::{PluginId, PluginLogin, PluginSetting, PluginSettings};
use kontofux_core::{AccountType, BankAccount, ConnectionKind, Currency, Database, LinkDecision};

use super::approval::approve;
use super::catalog::{discover, Listed, ReadContext, VerifiedPlugin};
use super::gate::{is_demo, new_login_ref};
use super::signature::{Signer, TrustRoots, UNSIGNED_SIGNER};
use crate::application::App;
use crate::change::Change;

/// The demo website plugin's id, its connection's name, and its account.
const DEMO_WEBSITE: &str = "demo-website";
pub const DEMO_CONNECTION: &str = "Demo Card (plugin)";
const DEMO_CARD_REFERENCE: &str = "demo-card";
const DEMO_CARD_GROUP: &str = "Credit Cards";
const DEMO_CARD_NAME: &str = "Demo Card";

/// Seeds `database` as the module docs say, from the `installed` bundles;
/// says which plugins it approved. Does nothing unless `dev_mode`.
pub fn seed(database: &mut Database, installed: &[VerifiedPlugin], dev_mode: bool) -> Vec<PluginId> {
    if !dev_mode {
        return Vec::new();
    }
    database.set_plugins_allowed(true);
    let mut approved: Vec<PluginId> = Vec::new();
    for plugin in installed {
        let demo = is_demo(&plugin.manifest.id) && plugin.signer == Signer::Unsigned;
        if demo && !approved.contains(&plugin.manifest.id) && approve(database, plugin, dev_mode).is_ok() {
            approved.push(plugin.manifest.id.clone());
        }
    }
    if approved.iter().any(|plugin| plugin.as_str() == DEMO_WEBSITE) {
        add_demo_card(database);
    }
    approved
}

/// The demo website plugin's connection, with its card linked to a new
/// account (its transactions come with the first sync).
fn add_demo_card(database: &mut Database) {
    let (Ok(plugin), Ok(settings), Ok(login)) = (
        PluginId::new(DEMO_WEBSITE),
        PluginSettings::new([PluginSetting { key: "username".into(), value: "demo".into() }]),
        new_login_ref(),
    ) else {
        log::warn!("Dev mode: could not set up the demo plugin's connection");
        return;
    };
    let backend = plugin.backend_id();
    let kind = ConnectionKind::Plugin(PluginLogin { plugin, signer: UNSIGNED_SIGNER, settings });
    let connection = database.add_bank_connection(DEMO_CONNECTION.into(), kind, backend, Some(login));
    let card = BankAccount {
        backend_ref: Some(DEMO_CARD_REFERENCE.into()),
        name: Some(DEMO_CARD_NAME.into()),
        currency: Some(Currency::EUR),
        account_type: Some(AccountType::CreditCard),
        ..BankAccount::default()
    };
    let decision = LinkDecision::Create { group: DEMO_CARD_GROUP.into(), name: DEMO_CARD_NAME.into() };
    if let Err(e) = database.link_bank_accounts(connection, &[(card, decision)]) {
        log::warn!("Dev mode: could not link the demo plugin's card: {e:?}");
    }
}

/// Seeds the session's database, just created in dev mode, with the demo
/// plugins installed in the plugin directories (read on a worker).
pub async fn seed_new_dev_database(app: &App) {
    if !crate::dev_mode::is_dev_mode() {
        return;
    }
    let directories = app.dirs().plugin_dirs();
    let listed = crate::worker::run("plugin-catalog", move || {
        // Only unsigned demo plugins are approved: no developer key is
        // trusted in a new database.
        let registry = kontofux_core::PluginRegistry::default();
        discover(
            &directories.list(),
            &ReadContext { roots: &TrustRoots::built_in(), registry: &registry, dev_mode: true },
        )
    })
    .await;
    let Ok(listed) = listed else {
        log::warn!("Dev mode: could not read the plugin directories");
        return;
    };
    let installed: Vec<VerifiedPlugin> = listed
        .into_iter()
        .filter_map(|listed| match listed {
            Listed::Plugin(plugin) => Some(*plugin),
            _ => None,
        })
        .collect();
    let approved = app.mutate(Change::Hidden, |database| seed(database, &installed, crate::dev_mode::is_dev_mode()));
    log::info!("Dev mode: plugins allowed, demo plugins approved: {:?}", approved.unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::super::catalog::tests::verified;
    use super::super::signature::Trust;
    use super::*;

    fn installed() -> Vec<VerifiedPlugin> {
        vec![
            verified("demo-website", "0.1.0", Signer::Unsigned, Trust::Unsigned),
            verified("demo-aggregator", "0.1.0", Signer::Unsigned, Trust::Unsigned),
            // Unsigned but no demo, and a demo id signed: neither is seeded.
            verified("own-plugin", "1.0.0", Signer::Unsigned, Trust::Unsigned),
            verified(
                "demo-signed",
                "1.0.0",
                Signer::Key { signer: kontofux_core::plugin::SignerId::from_bytes([3; 32]), key_id: [3; 8] },
                Trust::Project,
            ),
        ]
    }

    #[test]
    fn a_dev_database_gets_the_demo_plugins_and_their_card() {
        let mut database = Database::default();
        let approved = seed(&mut database, &installed(), true);
        let names: Vec<&str> = approved.iter().map(PluginId::as_str).collect();
        assert_eq!(names, ["demo-website", "demo-aggregator"]);
        let registry = database.plugins();
        assert!(registry.allowed());
        assert!(registry.approval(&PluginId::new("demo-website").unwrap()).is_some_and(|approval| approval.enabled));
        assert!(registry.approval(&PluginId::new("own-plugin").unwrap()).is_none());
        assert!(registry.approval(&PluginId::new("demo-signed").unwrap()).is_none());
        let connection = database.bank_connections.iter().find(|c| c.name == DEMO_CONNECTION).unwrap();
        let login = connection.kind.plugin().unwrap();
        assert_eq!((login.plugin.as_str(), login.signer), ("demo-website", UNSIGNED_SIGNER));
        assert!(connection.backend_ref.as_deref().is_some_and(kontofux_core::plugin::is_plugin_login_ref));
        let links: Vec<_> = database.account_links.iter().filter(|link| link.connection_id == connection.id).collect();
        assert_eq!(links.len(), 1);
        let card = database.account(links[0].account_id).unwrap();
        assert_eq!((card.name.as_str(), card.account_type), (DEMO_CARD_NAME, AccountType::CreditCard));
    }

    #[test]
    fn outside_dev_mode_nothing_is_seeded() {
        let mut database = Database::default();
        assert!(seed(&mut database, &installed(), false).is_empty());
        assert_eq!(database, Database::default());
    }

    #[test]
    fn without_the_demo_website_there_is_no_demo_card() {
        let mut database = Database::default();
        let only_aggregator = vec![verified("demo-aggregator", "0.1.0", Signer::Unsigned, Trust::Unsigned)];
        assert_eq!(seed(&mut database, &only_aggregator, true).len(), 1);
        assert!(database.plugins().allowed());
        assert!(database.bank_connections.is_empty());
    }
}
