/* plugin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The assistant's steps for a connection through a plugin: the choice
// between FinTS and the enabled plugins (read on a worker), the plugin's
// settings form (its manifest's fields, the connection's name, an account
// service's access credentials or "Remember Password"), then connecting
// (the plugin's new login under the reference the app chose, then its
// accounts), and the accounts and summary pages shared with FinTS. What is
// decided and said is `kontofux_app::plugin_setup`.
//
// The credentials and the wish to remember stay in the assistant's PIN
// storage for the steps that follow; they are dropped before each step
// should the plugin's approval have changed (`keep_plugin_secret`), and
// the connection is stored only while the approval and the new login's
// state are still there.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use kontofux_app::plugin_setup::{
    asks_for_credentials, choice_subtitle, credential_bundle, initial_storage, is_service, keep_setup_secret, login_of,
    offers_remember, read_credential_file_later, secret_title, setting_title, settings_of, setup_choices,
    PluginSetupTexts,
};
use kontofux_app::plugins::{self, VerifiedPlugin};
use kontofux_app::plugins_page::service_note;
use kontofux_banking::{SetupRequest, SetupResponse};
use kontofux_core::plugin::PluginCredentials;
use kontofux_core::{ConnectionKind, PinStorage};

use super::{action_button, page, pin_summary, plain_row, Assistant, Connecting};
use crate::application::KontofuxApplication;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::widgets::mark_invalid;
use kontofux_app::bank_setup::SetupStep;

/// The connection being set up through a plugin.
pub(super) struct PluginSetup {
    pub(super) plugin: VerifiedPlugin,
    pub(super) name: String,
    pub(super) kind: ConnectionKind,
    /// The secret its approval declared when the setup started.
    pub(super) credentials: PluginCredentials,
}

impl PluginSetup {
    /// The summary's rows of the connection: its plugin, settings and
    /// secret.
    pub(super) fn add_summary_rows(&self, group: &adw::PreferencesGroup, pin: &PinStorage) {
        let texts = PluginSetupTexts::new();
        group.add(&plain_row(&texts.plugin, Some(&self.plugin.manifest.name)));
        if let Some(login) = self.kind.plugin() {
            for field in &self.plugin.manifest.settings {
                if let Some(value) = login.settings.get(&field.key) {
                    group.add(&plain_row(&setting_title(field.kind, &field.label), Some(value)));
                }
            }
        }
        if let Some(title) = secret_title(self.credentials) {
            group.add(&plain_row(&title, Some(&pin_summary(pin))));
        }
    }
}

/// Whether "Add Connection" may offer plugins: the build runs them,
/// "Allow Plugins" is on and one is switched on. (Which are installed is
/// read later, on a worker.)
pub(super) fn offers_plugins(app: &KontofuxApplication) -> bool {
    app.core().dirs().plugin_host().is_some()
        && app
            .core()
            .with_database(|database| {
                let registry = database.plugins();
                registry.allowed() && registry.approvals().iter().any(|approval| approval.enabled)
            })
            .unwrap_or(false)
}

/// Why a plugin setup can't be stored.
pub(super) fn changed_text() -> String {
    PluginSetupTexts::new().changed
}

impl Assistant {
    /// Drops the plugin setup's secret in memory if the plugin's approval
    /// changed since the setup started.
    pub(super) fn keep_plugin_secret(&self, app: &KontofuxApplication) {
        let setup = self.plugin.borrow();
        let Some(setup) = setup.as_ref() else { return };
        let storage = self.pin.take();
        let kept = app
            .core()
            .with_database(|database| keep_setup_secret(database, &setup.kind, setup.credentials, storage))
            .unwrap_or(PinStorage::Off);
        self.pin.replace(kept);
    }

    /// The first page when plugins are offered: FinTS, then the plugins
    /// that can be set up.
    pub(super) fn choice_page(self: &Rc<Self>) -> adw::NavigationPage {
        let texts = PluginSetupTexts::new();
        let group = plain_text::preferences_group(&texts.choice_title, &texts.choice_description);
        let spinner = adw::Spinner::new();
        group.set_header_suffix(Some(&spinner));
        let fints = plain_text::action_row(&texts.fints, &texts.fints_subtitle);
        fints.set_activatable(true);
        fints.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let weak = Rc::downgrade(self);
        fints.connect_activated(move |_| {
            if let Some(assistant) = weak.upgrade() {
                assistant.choose_fints();
            }
        });
        group.add(&fints);
        let content = adw::PreferencesPage::new();
        content.add(&group);

        if let Some(app) = self.app() {
            let core = app.core().clone();
            let (weak, group, spinner) = (Rc::downgrade(self), group.downgrade(), spinner.downgrade());
            glib::spawn_future_local(async move {
                let listed = plugins::installed(&core).await;
                if let Some(spinner) = spinner.upgrade() {
                    spinner.set_visible(false);
                }
                let (Some(assistant), Some(group), Some(listed)) = (weak.upgrade(), group.upgrade(), listed) else {
                    return;
                };
                let dev_mode = kontofux_app::dev_mode::is_dev_mode();
                let choices =
                    core.with_database(|database| setup_choices(database, &listed, dev_mode)).unwrap_or_default();
                for plugin in choices {
                    let row = plain_text::action_row(&plugin.manifest.name, &choice_subtitle(&plugin));
                    row.set_activatable(true);
                    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                    let weak = Rc::downgrade(&assistant);
                    row.connect_activated(move |_| {
                        if let Some(assistant) = weak.upgrade() {
                            assistant.choose_plugin(&plugin);
                        }
                    });
                    group.add(&row);
                }
            });
        }
        super::page(&gettextrs::gettext("Add Bank Connection"), &content, None)
    }

    /// Starts over with what another choice left behind.
    fn reset_choice(self: &Rc<Self>) {
        self.remove_created_login();
        self.plugin.replace(None);
        self.pin.replace(PinStorage::Off);
        self.login.replace(None);
        self.accounts.replace(Vec::new());
    }

    fn choose_fints(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        self.reset_choice();
        let bank = self.bank_code_page();
        self.navigation.push(&bank);
        self.bank_page.replace(Some(bank));
    }

    fn choose_plugin(self: &Rc<Self>, plugin: &VerifiedPlugin) {
        if self.busy.get() {
            return;
        }
        self.reset_choice();
        let settings = self.plugin_settings_page(plugin);
        self.navigation.push(&settings);
        self.login_page.replace(Some(settings));
    }

    /// The plugin's settings form, the connection's name and its secret.
    fn plugin_settings_page(self: &Rc<Self>, plugin: &VerifiedPlugin) -> adw::NavigationPage {
        let texts = PluginSetupTexts::new();
        let content = adw::PreferencesPage::new();
        let group = plain_text::preferences_group(&plugin.manifest.name, "");
        if is_service(plugin) {
            group.set_plain_description(&service_note(plugin.manifest.permissions.links.revoke.as_deref()));
        }
        let name = plain_text::entry_row(&texts.name);
        name.set_text(&plugin.manifest.name);
        group.add(&name);
        let fields: Vec<(String, adw::EntryRow)> = plugin
            .manifest
            .settings
            .iter()
            .map(|field| {
                let row = plain_text::entry_row(&setting_title(field.kind, &field.label));
                row.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
                group.add(&row);
                (field.key.clone(), row)
            })
            .collect();
        content.add(&group);

        let secret_group = adw::PreferencesGroup::new();
        let credentials = asks_for_credentials(plugin).then(|| {
            secret_group.set_plain_title(&texts.credentials);
            secret_group.set_plain_description(&texts.credentials_description);
            let row = plain_text::password_entry_row(&texts.credentials);
            let file = gtk::Button::builder().icon_name("document-open-symbolic").valign(gtk::Align::Center).build();
            file.add_css_class("flat");
            crate::widgets::set_tooltip_of_new(&file, &texts.choose_file);
            let target = row.downgrade();
            file.connect_clicked(move |button| {
                let (target, button) = (target.clone(), button.downgrade());
                glib::spawn_future_local(async move {
                    let parent = button.upgrade().and_then(|button| button.root()).and_downcast::<gtk::Window>();
                    let chooser = gtk::FileDialog::builder().title(PluginSetupTexts::new().choose_file).build();
                    let Ok(file) = chooser.open_future(parent.as_ref()).await else { return };
                    let Some(path) = file.path() else { return };
                    let read = read_credential_file_later(path).await;
                    let Some(row) = target.upgrade() else { return };
                    match read {
                        Ok(bundle) => row.set_text(bundle.expose()),
                        Err(_) => mark_invalid(&row, true),
                    }
                });
            });
            row.add_suffix(&file);
            secret_group.add(&row);
            row
        });
        let remember = offers_remember(plugin).then(|| {
            let row = plain_text::switch_row(&texts.remember_password);
            row.set_use_underline(true);
            row.set_subtitle(&texts.remember_password_subtitle);
            secret_group.add(&row);
            row
        });
        if credentials.is_some() || remember.is_some() {
            content.add(&secret_group);
        }

        let next = action_button(&texts.connect);
        let read = {
            let plugin = plugin.clone();
            let (name, fields) =
                (name.downgrade(), fields.iter().map(|(k, r)| (k.clone(), r.downgrade())).collect::<Vec<_>>());
            let (credentials, remember) =
                (credentials.as_ref().map(|row| row.downgrade()), remember.as_ref().map(|row| row.downgrade()));
            move || -> Option<(String, ConnectionKind, PinStorage)> {
                let name = name.upgrade()?.text().trim().to_owned();
                if name.is_empty() {
                    return None;
                }
                let values: Vec<(String, String)> = fields
                    .iter()
                    .filter_map(|(key, row)| row.upgrade().map(|row| (key.clone(), row.text().to_string())))
                    .collect();
                let settings = settings_of(&plugin, &values).ok()?;
                let entered = match &credentials {
                    Some(row) => Some(credential_bundle(&row.upgrade()?.text())?),
                    None => None,
                };
                let remember = remember.as_ref().and_then(|row| row.upgrade()).is_some_and(|row| row.is_active());
                let storage = initial_storage(plugin.manifest.permissions.credentials, entered, remember);
                Some((name, ConnectionKind::Plugin(login_of(&plugin, settings)), storage))
            }
        };
        let update = {
            let (next, read) = (next.downgrade(), read.clone());
            move || {
                if let Some(next) = next.upgrade() {
                    next.set_sensitive(read().is_some());
                }
            }
        };
        update();
        for (_, row) in &fields {
            let update = update.clone();
            row.connect_changed(move |_| update());
        }
        let changed = update.clone();
        name.connect_changed(move |_| changed());
        if let Some(row) = &credentials {
            let changed = update.clone();
            row.connect_changed(move |row| {
                mark_invalid(row, false);
                changed();
            });
        }
        let weak = Rc::downgrade(self);
        let plugin = plugin.clone();
        next.connect_clicked(move |_| {
            let (Some(assistant), Some((name, kind, storage))) = (weak.upgrade(), read()) else { return };
            if assistant.busy.get() {
                return;
            }
            let credentials = plugin.manifest.permissions.credentials;
            assistant.remove_created_login();
            assistant.backend.replace(Some(plugin.manifest.id.backend_id()));
            assistant.plugin.replace(Some(PluginSetup { plugin: plugin.clone(), name, kind, credentials }));
            assistant.pin.replace(storage);
            glib::spawn_future_local(async move { assistant.connect_plugin().await });
        });
        page(&texts.settings_title, &content, Some(&next))
    }

    /// Creates the plugin's login (under the reference the app chooses)
    /// and fetches its accounts, on the connecting page.
    async fn connect_plugin(self: &Rc<Self>) {
        let Some(app) = self.app() else { return };
        let texts = PluginSetupTexts::new();
        let connecting = Connecting::with_texts(&texts.connecting, &texts.connecting_description);
        self.navigation.push(&connecting.page);
        let progress = {
            let detail = connecting.detail.downgrade();
            let status = move |text: String| {
                if let Some(detail) = detail.upgrade() {
                    detail.set_text(&text);
                }
            };
            Rc::new(kontofux_app::bank_service::ProgressScope::inline(app.bank_service(), Rc::new(status)))
        };
        let weak = Rc::downgrade(&progress);
        connecting.cancel.connect_clicked(move |button| {
            if let Some(progress) = weak.upgrade() {
                button.set_sensitive(false);
                progress.cancel();
            }
        });
        let result = self.create_plugin_login().await;
        drop(progress);
        let Some(result) = result else { return };
        connecting.page.set_can_pop(true);
        match result {
            Ok(next) => {
                let pages: Vec<adw::NavigationPage> =
                    [self.choice_page.borrow().clone(), self.login_page.borrow().clone()]
                        .into_iter()
                        .flatten()
                        .chain([next])
                        .collect();
                self.navigation.replace(&pages);
            }
            Err((step, failure)) => self.show_connect_failure(&connecting, step, &failure, |assistant| {
                glib::spawn_future_local(async move { assistant.connect_plugin().await });
            }),
        }
    }

    /// The plugin's new login, then its accounts page; `None` if the
    /// assistant was closed meanwhile.
    async fn create_plugin_login(
        self: &Rc<Self>,
    ) -> Option<Result<adw::NavigationPage, (SetupStep, kontofux_app::bank_service::BankFailure)>> {
        use kontofux_app::bank_service::BankFailure;
        let (name, kind) = {
            let setup = self.plugin.borrow();
            let setup = setup.as_ref()?;
            (setup.name.clone(), setup.kind.clone())
        };
        let ConnectionKind::Plugin(login) = kind else { return None };
        // A login created for other settings is replaced.
        self.remove_created_login();
        let request = match plugins::create_login_request(name, login) {
            Ok(kontofux_banking::Request::Setup(request)) => request,
            Ok(_) | Err(_) => {
                return Some(Err((SetupStep::Connect, BankFailure::Unavailable("no login reference".into()))));
            }
        };
        let login = match self.request(request).await? {
            Ok(SetupResponse::Login(login)) => {
                self.created.replace(Some(login.clone()));
                login
            }
            Ok(_) => return Some(Err((SetupStep::Connect, BankFailure::Interrupted("unexpected response".into())))),
            Err(failure) => return Some(Err((SetupStep::Connect, failure))),
        };
        self.login.replace(Some(login.clone()));
        let refresh = SetupRequest::RefreshAccounts { connection: kontofux_app::bank_setup::connection_of(&login) };
        Some(match self.request(refresh).await? {
            Ok(SetupResponse::Accounts(accounts)) => {
                self.accounts.replace(accounts);
                self.accounts_page().ok_or((SetupStep::FetchAccounts, BankFailure::Locked))
            }
            Ok(_) => Err((SetupStep::FetchAccounts, BankFailure::Interrupted("unexpected response".into()))),
            Err(failure) => Err((SetupStep::FetchAccounts, failure)),
        })
    }
}
