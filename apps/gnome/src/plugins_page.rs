/* plugins_page.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Preferences → Plugins in the GNOME app: "Allow Plugins", one expander
// row per plugin (its switch, details, connections, Review, Remove and
// Forget), the plugin files Kontofux doesn't use, "Install from File…"
// with the consent to its permissions, and the Trusted Developers dialog.
// What is decided and said is `kontofux_app::plugins_page` and the
// commands of `kontofux_app::plugins`; the bundles are read on a worker.
// A handful of plugins at most: preferences groups, not list views.
//
// Only while unlocked: the approvals and trusted keys live in the
// encrypted database.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use kontofux_app::plugins::ForgetError;
use kontofux_app::plugins::{self, ApprovalState, Listed, VerifiedPlugin};
use kontofux_app::plugins_page::{
    approval_error_text, busy_text, consent_question, disable_question, distrust_question, forget_question,
    install_message, key_error_text, plugin_list, remove_error_text, remove_question, signer_text, switch_error_text,
    FileItem, PluginItem, PluginList, PluginsPageTexts, TrustedDevelopersTexts,
};

use crate::application::KontofuxApplication;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::settings_dialog::KontofuxSettingsDialog;

/// Adds the Plugins page to the Preferences `dialog`.
pub(crate) fn add_page(dialog: &KontofuxSettingsDialog, app: &KontofuxApplication) {
    let texts = PluginsPageTexts::new();
    let page = adw::PreferencesPage::builder().name("plugins").icon_name("application-x-addon-symbolic").build();
    page.set_title(&texts.title);
    let view = PluginsView::new(app, dialog, &page, texts);
    view.build();
    let weak = Rc::downgrade(&view);
    dialog.connect_date_format(move || {
        if let Some(view) = weak.upgrade() {
            view.refresh();
        }
    });
    dialog.add(&page);
    crate::widgets::keep_until_closed(dialog, view);
}

/// The page's widgets and state.
struct PluginsView {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: glib::WeakRef<KontofuxSettingsDialog>,
    texts: PluginsPageTexts,
    general: adw::PreferencesGroup,
    plugins_group: adw::PreferencesGroup,
    files_group: adw::PreferencesGroup,
    spinner: adw::Spinner,
    rows: RefCell<Vec<(adw::PreferencesGroup, gtk::Widget)>>,
    /// Counts the loads: only the newest one's result is shown.
    loads: Cell<u64>,
}

impl PluginsView {
    fn new(
        app: &KontofuxApplication,
        dialog: &KontofuxSettingsDialog,
        page: &adw::PreferencesPage,
        texts: PluginsPageTexts,
    ) -> Rc<Self> {
        let general = adw::PreferencesGroup::new();
        let plugins_group = plain_text::preferences_group(&texts.plugins_group, "");
        let spinner = adw::Spinner::new();
        plugins_group.set_header_suffix(Some(&spinner));
        let files_group = plain_text::preferences_group(&texts.files_group, &texts.files_description);
        files_group.set_visible(false);
        page.add(&general);
        page.add(&plugins_group);
        page.add(&files_group);
        Rc::new(PluginsView {
            app: app.downgrade(),
            dialog: dialog.downgrade(),
            texts,
            general,
            plugins_group,
            files_group,
            spinner,
            rows: RefCell::default(),
            loads: Cell::new(0),
        })
    }

    fn toast(&self, message: &str) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.show_toast(message);
        }
    }

    fn alert(&self, heading: &str, body: &str) {
        if let Some(dialog) = self.dialog.upgrade() {
            crate::widgets::alert(&dialog, heading, body);
        }
    }

    fn ask(self: &Rc<Self>, question: &kontofux_app::message::Question, on_confirm: impl Fn(&Rc<Self>) + 'static) {
        let Some(dialog) = self.dialog.upgrade() else { return };
        let weak = Rc::downgrade(self);
        crate::widgets::ask(&dialog, question, move || {
            if let Some(view) = weak.upgrade() {
                on_confirm(&view);
            }
        });
    }

    /// The fixed rows: "Allow Plugins", Install, Trusted Developers; or why
    /// there is nothing to manage.
    fn build(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        if app.core().dirs().plugin_host().is_none() {
            self.general.set_plain_description(&self.texts.no_plugin_host);
            self.hide_lists();
            return;
        }
        let Some(allowed) = app.core().with_database(|database| database.plugins().allowed()) else {
            self.general.set_plain_description(&self.texts.unlock_to_manage);
            self.hide_lists();
            return;
        };
        let allow = plain_text::switch_row(&self.texts.allow);
        allow.set_use_underline(true);
        allow.set_subtitle(&self.texts.allow_subtitle);
        allow.set_active(allowed);
        let weak = Rc::downgrade(self);
        let reverting = Rc::new(Cell::new(false));
        allow.connect_active_notify(move |row| {
            if reverting.get() {
                return;
            }
            let Some(view) = weak.upgrade() else { return };
            let Some(app) = view.app.upgrade() else { return };
            if let Err(error) = plugins::set_allowed(app.core(), app.bank_service(), row.is_active()) {
                // Shows what holds.
                reverting.set(true);
                row.set_active(!row.is_active());
                reverting.set(false);
                view.toast(&switch_error_text(error));
            }
        });
        let install = plain_text::button_row(&self.texts.install);
        install.set_use_underline(true);
        install.set_start_icon_name(Some("document-open-symbolic"));
        let weak = Rc::downgrade(self);
        install.connect_activated(move |_| {
            if let Some(view) = weak.upgrade() {
                glib::spawn_future_local(async move { view.choose_and_install().await });
            }
        });
        let trusted = plain_text::button_row(&self.texts.trusted_developers);
        trusted.set_use_underline(true);
        trusted.set_end_icon_name(Some("go-next-symbolic"));
        let weak = Rc::downgrade(self);
        trusted.connect_activated(move |_| {
            if let Some(view) = weak.upgrade() {
                view.present_trusted_developers();
            }
        });
        self.general.add(&allow);
        self.general.add(&install);
        self.general.add(&trusted);
        self.refresh();
    }

    fn hide_lists(&self) {
        self.plugins_group.set_visible(false);
        self.files_group.set_visible(false);
    }

    /// Reads the bundles (on a worker), approves the updates that need no
    /// one's say, and shows them.
    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let load = self.loads.get() + 1;
        self.loads.set(load);
        self.spinner.set_visible(true);
        let core = app.core().clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let refreshed = plugins::refresh(&core).await;
            let Some(view) = weak.upgrade() else { return };
            if view.loads.get() != load {
                return;
            }
            view.spinner.set_visible(false);
            let Some((listed, _)) = refreshed else { return };
            let user_dir = core.dirs().user_plugins_dir();
            if let Some(list) = core.with_database(|database| plugin_list(database, &listed, &user_dir)) {
                view.show(&list);
            }
        });
    }

    fn show(self: &Rc<Self>, list: &PluginList) {
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        let mut rows = Vec::new();
        self.plugins_group.set_plain_description(if list.plugins.is_empty() { &self.texts.no_plugins } else { "" });
        for item in &list.plugins {
            let row = self.plugin_row(item);
            self.plugins_group.add(&row);
            rows.push((self.plugins_group.clone(), row.upcast()));
        }
        for file in &list.files {
            let row = self.file_row(file);
            self.files_group.add(&row);
            rows.push((self.files_group.clone(), row.upcast()));
        }
        self.files_group.set_visible(!list.files.is_empty());
        self.rows.replace(rows);
    }

    fn plugin_row(self: &Rc<Self>, item: &PluginItem) -> adw::ExpanderRow {
        let subtitle = match &item.status {
            Some(status) => format!("{}\n{status}", item.subtitle),
            None => item.subtitle.clone(),
        };
        let row = plain_text::expander_row(&item.title, &subtitle);
        if let Some(enabled) = item.enabled {
            let switch = gtk::Switch::builder().active(enabled).valign(gtk::Align::Center).build();
            switch.update_property(&[gtk::accessible::Property::Label(&self.texts.enabled)]);
            let weak = Rc::downgrade(self);
            let item_for_switch = item.clone();
            let reverting = Rc::new(Cell::new(false));
            switch.connect_active_notify(move |switch| {
                if reverting.get() {
                    return;
                }
                if let Some(view) = weak.upgrade() {
                    view.switch_plugin(switch, &item_for_switch, &reverting);
                }
            });
            row.add_suffix(&switch);
        }
        for (title, value) in &item.details {
            let detail = plain_text::action_row(title, value);
            detail.add_css_class("property");
            detail.set_subtitle_selectable(true);
            row.add_row(&detail);
        }
        if !item.connections.is_empty() {
            let connections = plain_text::action_row(&self.texts.connections, &item.connections.join(", "));
            connections.add_css_class("property");
            row.add_row(&connections);
        }
        if let Some((plugin, state)) = &item.review {
            row.add_row(&self.review_row(plugin, state));
        }
        if let Some(path) = &item.removable {
            let remove = plain_text::button_row(&self.texts.remove);
            remove.set_use_underline(true);
            remove.add_css_class("destructive-action");
            let (weak, path, connections) = (Rc::downgrade(self), path.clone(), item.connections.len());
            let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            remove.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.confirm_remove(path.clone(), &file_name, connections);
                }
            });
            row.add_row(&remove);
        }
        if item.forgettable {
            let forget = plain_text::button_row(&self.texts.forget);
            forget.set_use_underline(true);
            forget.add_css_class("destructive-action");
            let (weak, item) = (Rc::downgrade(self), item.clone());
            forget.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    let question = forget_question(&item);
                    let id = item.id.clone();
                    view.ask(&question, move |view| view.forget(&id));
                }
            });
            row.add_row(&forget);
        }
        row
    }

    fn review_row(self: &Rc<Self>, plugin: &VerifiedPlugin, state: &ApprovalState) -> adw::ButtonRow {
        let review = plain_text::button_row(&self.texts.review);
        review.set_use_underline(true);
        let (weak, plugin, state) = (Rc::downgrade(self), plugin.clone(), state.clone());
        review.connect_activated(move |_| {
            if let Some(view) = weak.upgrade() {
                view.offer_approval(&plugin, &state);
            }
        });
        review
    }

    fn file_row(self: &Rc<Self>, file: &FileItem) -> adw::ActionRow {
        let subtitle = match &file.signer {
            Some(signer) => format!("{}\n{signer}", file.subtitle),
            None => file.subtitle.clone(),
        };
        let row = plain_text::action_row(&file.title, &subtitle);
        row.set_subtitle_selectable(true);
        if let Some((plugin, state)) = &file.review {
            let review = gtk::Button::builder().valign(gtk::Align::Center).use_underline(true).build();
            review.set_label(&self.texts.review);
            let (weak, plugin, state) = (Rc::downgrade(self), plugin.clone(), state.clone());
            review.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.offer_approval(&plugin, &state);
                }
            });
            row.add_suffix(&review);
        }
        if let Some(path) = &file.removable {
            let remove = gtk::Button::builder().icon_name("user-trash-symbolic").valign(gtk::Align::Center).build();
            remove.add_css_class("flat");
            crate::widgets::set_tooltip_of_new(&remove, &self.texts.remove_tooltip);
            let (weak, path, name) = (Rc::downgrade(self), path.clone(), file.title.clone());
            remove.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.confirm_remove(path.clone(), &name, 0);
                }
            });
            row.add_suffix(&remove);
        }
        row
    }

    /// The plugin's switch was flipped: off asks first where it must (an
    /// account service with connections), and stops a running operation of
    /// it at once. Refused or cancelled, the switch goes back (`reverting`
    /// keeps that from counting as a flip).
    fn switch_plugin(self: &Rc<Self>, switch: &gtk::Switch, item: &PluginItem, reverting: &Rc<Cell<bool>>) {
        let Some(app) = self.app.upgrade() else { return };
        let on = switch.is_active();
        let revert = {
            let (switch, reverting) = (switch.downgrade(), Rc::clone(reverting));
            move |to: bool| {
                if let Some(switch) = switch.upgrade() {
                    reverting.set(true);
                    switch.set_active(to);
                    reverting.set(false);
                }
            }
        };
        let apply = {
            let (app, id, weak, revert) = (app.downgrade(), item.id.clone(), Rc::downgrade(self), revert.clone());
            move |on: bool| {
                let (Some(app), Some(view)) = (app.upgrade(), weak.upgrade()) else { return };
                if let Err(error) = plugins::set_enabled(app.core(), app.bank_service(), &id, on) {
                    revert(!on);
                    view.toast(&switch_error_text(error));
                }
            }
        };
        match (on, disable_question(item)) {
            (false, Some(question)) => {
                let Some(dialog) = self.dialog.upgrade() else { return };
                let alert = adw::AlertDialog::new(question.message.heading.as_deref(), Some(&question.message.body));
                alert.set_heading_use_markup(false);
                alert.set_body_use_markup(false);
                alert.add_response("cancel", &question.cancel);
                alert.add_response("confirm", &question.confirm);
                let appearance = if question.destructive {
                    adw::ResponseAppearance::Destructive
                } else {
                    adw::ResponseAppearance::Suggested
                };
                alert.set_response_appearance("confirm", appearance);
                alert.set_default_response(Some("cancel"));
                alert.set_close_response("cancel");
                alert.connect_response(None, move |_, response| {
                    if response == "confirm" {
                        apply(false);
                    } else {
                        // Stays on.
                        revert(true);
                    }
                });
                alert.present(Some(&dialog));
            }
            _ => apply(on),
        }
    }

    /// Asks for consent to `plugin` in `state`, then approves it.
    fn offer_approval(self: &Rc<Self>, plugin: &VerifiedPlugin, state: &ApprovalState) {
        let Some(question) = consent_question(plugin, state) else { return };
        let plugin = plugin.clone();
        self.ask(&question, move |view| {
            let Some(app) = view.app.upgrade() else { return };
            match plugins::approve_plugin(app.core(), app.bank_service(), &plugin) {
                Ok(()) => view.toast(&view.texts.approved),
                Err(error) => view.toast(&approval_error_text(error)),
            }
            view.refresh();
        });
    }

    fn forget(self: &Rc<Self>, id: &kontofux_core::plugin::PluginId) {
        let Some(app) = self.app.upgrade() else { return };
        match plugins::forget(app.core(), app.bank_service(), id) {
            Ok(_) => self.toast(&self.texts.forgotten),
            Err(ForgetError::Running) => self.toast(&busy_text()),
            Err(ForgetError::Locked) => self.toast(&self.texts.unlock_to_manage),
        }
        self.refresh();
    }

    fn confirm_remove(self: &Rc<Self>, path: PathBuf, file_name: &str, connections: usize) {
        let question = remove_question(file_name, connections);
        self.ask(&question, move |view| {
            let Some(app) = view.app.upgrade() else { return };
            let removing = plugins::remove_file(app.core(), path.clone());
            let weak = Rc::downgrade(view);
            glib::spawn_future_local(async move {
                let removed = removing.await;
                let Some(view) = weak.upgrade() else { return };
                if let Err(error) = removed {
                    view.toast(&remove_error_text(error));
                }
                view.refresh();
            });
        });
    }

    /// "Install from File…": the file chooser, the install (on a worker),
    /// then the consent to an approvable plugin, or what came of it.
    async fn choose_and_install(self: Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&self.texts.bundle_filter));
        filter.add_pattern("*.kfxplugin");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let chooser =
            gtk::FileDialog::builder().title(&self.texts.choose_file).filters(&filters).default_filter(&filter).build();
        let parent = self.dialog.upgrade().and_then(|dialog| dialog.root()).and_downcast::<gtk::Window>();
        let Ok(file) = chooser.open_future(parent.as_ref()).await else { return };
        let Some(path) = file.path() else {
            self.toast(&self.texts.only_local_files);
            return;
        };
        let installed = plugins::install_file(app.core(), path).await;
        self.refresh();
        let approvable = match &installed {
            Ok(installed) => match &installed.listed {
                Listed::Plugin(plugin) => app
                    .core()
                    .with_database(|database| plugins::approval_state(database, plugin))
                    .map(|state| (plugin.as_ref().clone(), state)),
                _ => None,
            },
            Err(_) => None,
        };
        match approvable {
            Some((plugin, state)) if consent_question(&plugin, &state).is_some() => {
                self.offer_approval(&plugin, &state);
            }
            _ => {
                let message = install_message(&installed);
                match &message.heading {
                    Some(heading) => self.alert(heading, &message.body),
                    None => self.toast(&message.body),
                }
            }
        }
    }

    fn present_trusted_developers(self: &Rc<Self>) {
        let (Some(app), Some(parent)) = (self.app.upgrade(), self.dialog.upgrade()) else { return };
        let texts = TrustedDevelopersTexts::new();
        let page = adw::PreferencesPage::new();
        let keys_group = plain_text::preferences_group(&texts.title, &texts.description);
        let add_group = plain_text::preferences_group(&texts.add_group, &texts.warning);
        page.add(&keys_group);
        page.add(&add_group);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&page));
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&toasts));
        let dialog = adw::Dialog::builder().content_width(520).content_height(560).child(&view).build();
        dialog.set_title(&texts.title);
        let developers = Rc::new(TrustedDevelopers {
            app: app.downgrade(),
            texts,
            keys_group,
            toasts,
            rows: RefCell::default(),
            changed: {
                let weak = Rc::downgrade(self);
                Box::new(move || {
                    if let Some(view) = weak.upgrade() {
                        view.refresh();
                    }
                })
            },
        });
        developers.add_form(&add_group);
        developers.show();
        crate::widgets::keep_until_closed(&dialog, Rc::clone(&developers));
        dialog.present(Some(&parent));
    }
}

/// The Trusted Developers dialog: the keys the user trusts, and adding one
/// by its fingerprint or public key.
struct TrustedDevelopers {
    app: glib::WeakRef<KontofuxApplication>,
    texts: TrustedDevelopersTexts,
    keys_group: adw::PreferencesGroup,
    toasts: adw::ToastOverlay,
    rows: RefCell<Vec<adw::ActionRow>>,
    /// The plugin list may read differently now.
    changed: Box<dyn Fn()>,
}

impl TrustedDevelopers {
    fn toast(&self, message: &str) {
        self.toasts.add_toast(plain_text::toast(message));
    }

    fn show(self: &Rc<Self>) {
        for row in self.rows.take() {
            self.keys_group.remove(&row);
        }
        let Some(app) = self.app.upgrade() else { return };
        let keys = app.core().with_database(|database| database.plugins().trusted_keys().to_vec()).unwrap_or_default();
        let mut rows = Vec::new();
        for key in keys {
            let row = plain_text::action_row(&key.name, &signer_text(&key.signer, None));
            row.set_subtitle_selectable(true);
            let remove = gtk::Button::builder().icon_name("user-trash-symbolic").valign(gtk::Align::Center).build();
            remove.add_css_class("flat");
            crate::widgets::set_tooltip_of_new(&remove, &self.texts.remove);
            let (weak, signer, question) = (Rc::downgrade(self), key.signer, distrust_question(&key.name, &key.signer));
            remove.connect_clicked(move |button| {
                let weak = weak.clone();
                crate::widgets::ask(button, &question, move || {
                    let Some(developers) = weak.upgrade() else { return };
                    let Some(app) = developers.app.upgrade() else { return };
                    match plugins::distrust(app.core(), app.bank_service(), &signer) {
                        Ok(_) => {
                            developers.show();
                            (developers.changed)();
                        }
                        Err(error) => developers.toast(&key_error_text(error)),
                    }
                });
            });
            row.add_suffix(&remove);
            self.keys_group.add(&row);
            rows.push(row);
        }
        self.keys_group.set_plain_description(if rows.is_empty() { &self.texts.none } else { &self.texts.description });
        self.rows.replace(rows);
    }

    fn add_form(self: &Rc<Self>, group: &adw::PreferencesGroup) {
        let key = plain_text::entry_row(&self.texts.key);
        let name = plain_text::entry_row(&self.texts.name);
        let add = plain_text::button_row(&self.texts.add);
        add.set_use_underline(true);
        add.add_css_class("suggested-action");
        add.set_sensitive(false);
        let update = {
            let (key, name, add) = (key.downgrade(), name.downgrade(), add.downgrade());
            move || {
                let (Some(key), Some(name), Some(add)) = (key.upgrade(), name.upgrade(), add.upgrade()) else { return };
                let key_ok = plugins::parse_developer_key(&key.text()).is_some();
                crate::widgets::mark_invalid(&key, !key.text().is_empty() && !key_ok);
                add.set_sensitive(key_ok && plugins::developer_name(&name.text()).is_some());
            }
        };
        let changed = update.clone();
        key.connect_changed(move |_| changed());
        name.connect_changed(move |_| update());
        let (weak, key_row, name_row) = (Rc::downgrade(self), key.downgrade(), name.downgrade());
        add.connect_activated(move |_| {
            let (Some(developers), Some(key), Some(name)) = (weak.upgrade(), key_row.upgrade(), name_row.upgrade())
            else {
                return;
            };
            let Some(app) = developers.app.upgrade() else { return };
            let Some(signer) = plugins::parse_developer_key(&key.text()) else {
                developers.toast(&developers.texts.bad_key);
                return;
            };
            match plugins::trust(app.core(), signer, &name.text()) {
                Ok(()) => {
                    key.set_text("");
                    name.set_text("");
                    developers.show();
                    (developers.changed)();
                }
                Err(error) => developers.toast(&key_error_text(error)),
            }
        });
        group.add(&key);
        group.add(&name);
        group.add(&add);
    }
}
