/* bank_connections.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The "Bank Connections" dialog: lists the stored connections and, per
// connection, shows bank, login, TAN method and linked accounts, with the
// actions "Change TAN Method", "Refresh Accounts" and "Remove Connection",
// and the "Remember PIN" switch (turning it off forgets a stored PIN). Where
// the bank has a list of recipients the login trusts, or of its exemption
// orders, it opens from here (`trusted_payees_view`, `exemption_orders_view`).
//
// An `AdwDialog` with an `AdwNavigationView` (list → details → forms).
// Every change is stored in the database right away and saved; the
// banking backend is asked through `bank_service::setup` (its state is
// stored by the bank service). Removing a connection keeps the accounts
// and their transactions; only the links and the backend's login go.
// What the dialog shows of a connection and its texts are
// `kontofux_app::bank_connections`.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{LoginInfo, LoginStatus, SetupRequest, SetupResponse};
use kontofux_banking_app::sync::SyncScope;
use kontofux_core::{Date, PinChange};

use crate::application::KontofuxApplication;
use crate::bank_setup::{
    self, action_button, page, plain_row, show_failure, show_failure_for, AccountLinkForm, TanMediumForm, TanMethodForm,
};
use crate::date_row::DateRow;
use crate::iban_text;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_connections::{
    connection_ref, connection_subtitle, credentials_texts, removal_text, secret_control, secret_group_texts,
    secret_status_text, unsettled_orders, ConnectionInfo, PinStatus, SecretControl,
};
use kontofux_app::bank_service::{BankFailure, Counterpart};
use kontofux_app::bank_setup::{accounts_not_linked_text, connection_of};
use kontofux_app::change::Change;
use kontofux_app::date_row::{first_day_label, first_day_rules};
use kontofux_app::iban_text::{IbanText, Piece};
use kontofux_app::plugins::{self, VerifiedPlugin};
use kontofux_app::plugins_page::{connection_status, connection_status_text};

/// How far back "Fetch Older Transactions" suggests to go, in days.
const HISTORY_PRESELECTION_DAYS: i64 = 365;

/// The dialog's state.
struct Connections {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: adw::Dialog,
    navigation: adw::NavigationView,
    busy: Cell<bool>,
    /// The installed plugins, once read (only if there are plugin
    /// connections): what their connections need is told from them.
    installed: RefCell<Option<Vec<VerifiedPlugin>>>,
}

/// Opens the dialog on `parent`. Needs the unlocked database.
pub(crate) fn present(app: &KontofuxApplication, parent: &impl IsA<gtk::Widget>) {
    if app.session().is_none() {
        return;
    }
    let dialog = adw::Dialog::new();
    dialog.set_title(&gettext("Bank Connections"));
    dialog.set_content_width(520);
    dialog.set_content_height(640);
    let navigation = adw::NavigationView::new();
    dialog.set_child(Some(&navigation));
    let connections = Rc::new(Connections {
        app: app.downgrade(),
        dialog: dialog.clone(),
        navigation,
        busy: Cell::new(false),
        installed: RefCell::default(),
    });
    connections.read_plugins();
    connections.navigation.add(&connections.list_page());
    // The dialog keeps the state alive while it is open.
    let keep = std::cell::RefCell::new(Some(Rc::clone(&connections)));
    dialog.connect_closed(move |_| {
        if let Some(connections) = keep.borrow_mut().take() {
            if connections.busy.get() {
                if let Some(app) = connections.app.upgrade() {
                    app.bank_service().cancel();
                }
            }
        }
    });
    dialog.present(Some(parent));
}

impl Connections {
    fn app(&self) -> Option<KontofuxApplication> {
        self.app.upgrade()
    }

    /// Reads the installed plugins on a worker if a connection uses one,
    /// then shows the list again with what each such connection needs.
    fn read_plugins(self: &Rc<Self>) {
        let Some(app) = self.app() else { return };
        let (uses_plugins, allowed) = app
            .core()
            .with_database(|database| {
                (database.bank_connections.iter().any(|c| c.kind.plugin().is_some()), database.plugins().allowed())
            })
            .unwrap_or((false, false));
        if !uses_plugins {
            return;
        }
        if !allowed {
            // Nothing is read while plugins are off: that is all they need.
            self.installed.replace(Some(Vec::new()));
            return;
        }
        let core = app.core().clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let listed = plugins::installed(&core).await;
            let Some(connections) = weak.upgrade() else { return };
            connections.installed.replace(listed.map(|listed| plugins::verified(&listed)));
            // Only while the list shows: never pulls the details away.
            if connections.navigation.navigation_stack().n_items() == 1 {
                connections.rebuild(None);
            }
        });
    }

    /// What the plugin connection `id` needs before it updates, if anything
    /// (`None` for FinTS, or while the plugins aren't read yet).
    fn plugin_status(&self, id: u64) -> Option<Result<(), BankFailure>> {
        let app = self.app()?;
        let installed = self.installed.borrow();
        let installed = installed.as_ref()?;
        let host = app.core().dirs().plugin_host().map(Path::to_path_buf);
        let dev_mode = kontofux_app::dev_mode::is_dev_mode();
        app.core().with_database(|database| {
            let connection = database.bank_connection(id).filter(|connection| connection.kind.plugin().is_some())?;
            Some(connection_status(database, connection, installed, host.as_deref(), dev_mode))
        })?
    }

    /// What to tell about the consent of the plugin connection `id`, and
    /// where to renew it.
    fn consent(&self, id: u64) -> Option<(kontofux_app::consent::ConsentNote, Option<String>)> {
        let app = self.app()?;
        let today = kontofux_app::dates::today();
        app.core()
            .with_database(|database| {
                let connection = database.bank_connection(id)?;
                let note = kontofux_app::consent::note(connection, today)?;
                Some((note, kontofux_app::consent::renew_link(database, connection)))
            })
            .flatten()
    }

    fn connection(&self, id: u64) -> Option<ConnectionInfo> {
        let app = self.app()?;
        let session = app.session();
        session.as_ref()?.database.bank_connection(id).map(ConnectionInfo::from)
    }

    /// Runs a setup request, refusing a second one meanwhile.
    async fn request(&self, request: SetupRequest) -> Option<Result<SetupResponse, BankFailure>> {
        let app = self.app()?;
        if self.busy.replace(true) {
            return None;
        }
        let result = app.bank_service().setup(request).await;
        self.busy.set(false);
        Some(result)
    }

    /// Shows the list (and, if given, the details of a connection) again
    /// after a change.
    fn rebuild(self: &Rc<Self>, details_of: Option<u64>) {
        let mut pages = vec![self.list_page()];
        if let Some(page) = details_of.and_then(|id| self.details_page(id)) {
            pages.push(page);
        }
        self.navigation.replace(&pages);
    }

    // -- List ------------------------------------------------------------------

    fn list_page(self: &Rc<Self>) -> adw::NavigationPage {
        let connections: Vec<ConnectionInfo> = self
            .app()
            .and_then(|app| {
                app.session()
                    .as_ref()
                    .map(|session| session.database.bank_connections.iter().map(ConnectionInfo::from).collect())
            })
            .unwrap_or_default();

        let add = gtk::Button::from_icon_name("list-add-symbolic");
        add.set_tooltip_text(Some(&gettext("Add Bank Connection")));
        let weak = Rc::downgrade(self);
        add.connect_clicked(move |_| {
            if let Some(connections) = weak.upgrade() {
                connections.add_connection();
            }
        });

        let content: gtk::Widget = if connections.is_empty() {
            let status = adw::StatusPage::new();
            status.set_icon_name(Some("network-server-symbolic"));
            status.set_title(&gettext("No Bank Connections"));
            status.set_plain_description(&gettext(
                "Connect a bank account via FinTS to fetch balances and transactions directly from your bank.",
            ));
            let button = gtk::Button::with_mnemonic(&gettext("_Add Bank Connection"));
            button.add_css_class("pill");
            button.add_css_class("suggested-action");
            button.set_halign(gtk::Align::Center);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(connections) = weak.upgrade() {
                    connections.add_connection();
                }
            });
            status.set_child(Some(&button));
            status.upcast()
        } else {
            let group = adw::PreferencesGroup::new();
            for connection in &connections {
                let mut subtitle = connection_subtitle(connection);
                if let Some(status) = self.plugin_status(connection.id).as_ref().and_then(connection_status_text) {
                    subtitle = format!("{subtitle} · {status}");
                }
                if let Some((note, _)) = self.consent(connection.id) {
                    subtitle = format!("{subtitle} · {}", kontofux_app::consent::short_text(note));
                }
                let row = plain_row(&connection.name, Some(&subtitle));
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                row.set_activatable(true);
                let (weak, id) = (Rc::downgrade(self), connection.id);
                row.connect_activated(move |_| {
                    if let Some(connections) = weak.upgrade() {
                        if let Some(page) = connections.details_page(id) {
                            connections.navigation.push(&page);
                        }
                    }
                });
                group.add(&row);
            }
            let preferences = adw::PreferencesPage::new();
            preferences.add(&group);
            preferences.upcast()
        };
        let header = adw::HeaderBar::new();
        header.pack_start(&add);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        adw::NavigationPage::new(&toolbar, &gettext("Bank Connections"))
    }

    fn add_connection(self: &Rc<Self>) {
        let Some(app) = self.app() else {
            return;
        };
        if let Some(assistant) = bank_setup::present(&app, &self.dialog) {
            let weak = Rc::downgrade(self);
            assistant.connect_closed(move |_| {
                if let Some(connections) = weak.upgrade() {
                    connections.rebuild(None);
                }
            });
        }
    }

    // -- Details -----------------------------------------------------------------

    fn details_page(self: &Rc<Self>, id: u64) -> Option<adw::NavigationPage> {
        let app = self.app()?;
        let connection = self.connection(id)?;
        let fints = connection.kind.fints();
        let content = adw::PreferencesPage::new();

        let login_group = adw::PreferencesGroup::new();
        login_group.set_plain_title(&gettext("Login"));
        if let Some(settings) = fints {
            login_group.add(&plain_row(&gettext("Bank Code"), Some(&settings.bank_code)));
            if let Some(bic) = &settings.bic {
                login_group.add(&plain_row(&gettext("BIC"), Some(bic)));
            }
            login_group.add(&plain_row(&gettext("FinTS Server Address"), Some(&settings.server_url)));
            login_group.add(&plain_row(&gettext("Login Name"), Some(&settings.user_id)));
            if let Some(customer_id) = &settings.customer_id {
                login_group.add(&plain_row(&gettext("Customer ID"), Some(customer_id)));
            }
        }
        if let Some(login) = connection.kind.plugin() {
            login_group.add(&plain_row(&gettext("Plugin"), Some(login.plugin.as_str())));
            for setting in login.settings.iter() {
                login_group.add(&plain_row(&setting.key, Some(&setting.value)));
            }
            if let Some(Err(failure)) = self.plugin_status(id) {
                let text = failure.user_message_for(Counterpart::Provider);
                login_group.add(&plain_row(&gettext("Status"), Some(&text)));
            }
            if let Some((note, link)) = self.consent(id) {
                let row = plain_row(&gettext("Access"), Some(&kontofux_app::consent::note_text(note)));
                if let Some(link) = link {
                    let renew = gtk::Button::with_mnemonic(&kontofux_app::consent::renew_label(None));
                    renew.set_valign(gtk::Align::Center);
                    renew.connect_clicked(move |button| {
                        crate::bank_sync::open_page(button.root().and_downcast::<gtk::Window>(), &link);
                    });
                    row.add_suffix(&renew);
                }
                login_group.add(&row);
            }
        }
        let last_sync = connection.last_sync.map_or_else(|| gettext("Never"), kontofux_app::dates::format_timestamp);
        login_group.add(&plain_row(&gettext("Last Synchronized"), Some(&last_sync)));
        if let Some(settings) = fints {
            let method = settings.tan_method.as_ref().map_or_else(
                || gettext("Not chosen"),
                |method| kontofux_app::bank_setup::tan_method_label(method.function, method.name.as_deref()),
            );
            login_group.add(&plain_row(&gettext("TAN Method"), Some(&method)));
            if let Some(medium) = &settings.tan_medium {
                login_group.add(&plain_row(&gettext("TAN Medium"), Some(medium)));
            }
        }
        content.add(&login_group);
        // What the connection keeps: a PIN or password to remember, or an
        // account service's credentials (entered in its setup).
        let credentials = connection.kind.plugin().and_then(|login| {
            app.core()
                .with_database(|database| {
                    database.plugins().approval(&login.plugin).map(|approval| approval.permissions.credentials)
                })
                .flatten()
        });
        match secret_control(&connection.kind, credentials, connection.pin) {
            SecretControl::Remember { plugin } => content.add(&self.pin_group(id, connection.pin, plugin)),
            SecretControl::Credentials { stored } => content.add(&self.credentials_group(id, stored)),
            SecretControl::Nothing => {}
        }

        let accounts_group = adw::PreferencesGroup::new();
        accounts_group.set_plain_title(&gettext("Linked Accounts"));
        let mut any_linked = false;
        {
            let session = app.session();
            let database = &session.as_ref()?.database;
            for link in database.account_links_of(id) {
                if let Some(account) = database.account(link.account_id) {
                    let sync = kontofux_app::bank_sync::last_sync_text(link.last_sync);
                    let number = match (&link.iban, &link.account_number) {
                        (Some(iban), _) => Some(Piece::Iban(iban.clone())),
                        (None, number) => number.clone().map(Piece::Text),
                    };
                    let detail = IbanText::join(number.into_iter().chain([Piece::Text(sync)]), "\n");
                    let row = plain_row(&account.name, None);
                    iban_text::set_subtitle(&row, &detail);
                    row.set_subtitle_selectable(true);
                    accounts_group.add(&row);
                    any_linked = true;
                }
            }
            if !any_linked {
                accounts_group.set_plain_description(&gettext("No accounts are linked to this connection."));
            }
        }
        content.add(&accounts_group);

        if any_linked {
            let sync_group = adw::PreferencesGroup::new();
            let sync_row = plain_text::button_row(&gettext("_Synchronize Now"));
            sync_row.set_use_underline(true);
            let history_row = plain_text::button_row(&gettext("Fetch _Older Transactions…"));
            history_row.set_use_underline(true);
            sync_group.add(&sync_row);
            sync_group.add(&history_row);
            content.add(&sync_group);
            let weak = Rc::downgrade(self);
            sync_row.connect_activated(move |_| {
                if let Some(connections) = weak.upgrade() {
                    glib::spawn_future_local(async move { connections.synchronize(id, None).await });
                }
            });
            let weak = Rc::downgrade(self);
            history_row.connect_activated(move |_| {
                if let Some(connections) = weak.upgrade() {
                    glib::spawn_future_local(async move { connections.fetch_older(id).await });
                }
            });
        }

        let lists = app.with_database(|db| (db.lists_trusted_payees(id), db.lists_exemption_orders(id)));
        let (trusted_payees, exemption_orders) = lists.unwrap_or_default();
        if trusted_payees || exemption_orders {
            let group = adw::PreferencesGroup::new();
            let add = |title: &str, present: fn(&KontofuxWindow, u64)| {
                let row = plain_text::button_row(title);
                row.set_use_underline(true);
                group.add(&row);
                row.connect_activated(move |row| {
                    if let Some(window) = row.root().and_downcast::<gtk::Window>().and_downcast::<KontofuxWindow>() {
                        present(&window, id);
                    }
                });
            };
            if trusted_payees {
                add(&gettext("Trusted Reci_pients"), crate::trusted_payees_view::present);
            }
            if exemption_orders {
                add(&gettext("_Exemption Orders"), crate::exemption_orders_view::present);
            }
            content.add(&group);
        }

        let actions = adw::PreferencesGroup::new();
        let tan_row = plain_text::button_row(&gettext("Change _TAN Method"));
        tan_row.set_use_underline(true);
        let refresh_row = plain_text::button_row(&gettext("_Refresh Accounts"));
        refresh_row.set_use_underline(true);
        let remove_row = plain_text::button_row(&gettext("Re_move Connection"));
        remove_row.set_use_underline(true);
        remove_row.add_css_class("destructive-action");
        for row in [&tan_row, &refresh_row, &remove_row] {
            actions.add(row);
        }
        tan_row.set_visible(fints.is_some());
        content.add(&actions);

        let weak = Rc::downgrade(self);
        tan_row.connect_activated(move |_| {
            if let Some(connections) = weak.upgrade() {
                glib::spawn_future_local(async move { connections.change_tan_method(id).await });
            }
        });
        let weak = Rc::downgrade(self);
        refresh_row.connect_activated(move |_| {
            if let Some(connections) = weak.upgrade() {
                glib::spawn_future_local(async move { connections.refresh_accounts(id).await });
            }
        });
        let weak = Rc::downgrade(self);
        remove_row.connect_activated(move |_| {
            if let Some(connections) = weak.upgrade() {
                glib::spawn_future_local(async move { connections.remove(id).await });
            }
        });

        Some(page(&connection.name, &content, None))
    }

    /// An account service's access credentials: whether they are stored,
    /// and "Forget Credentials" (asks first).
    fn credentials_group(self: &Rc<Self>, id: u64, stored: bool) -> adw::PreferencesGroup {
        let texts = credentials_texts(stored);
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&texts.title);
        group.set_plain_description(&texts.status);
        if stored {
            let forget = plain_text::button_row(&texts.forget);
            forget.set_use_underline(true);
            forget.add_css_class("destructive-action");
            let (weak, question) = (Rc::downgrade(self), texts.question);
            forget.connect_activated(move |row| {
                let weak = weak.clone();
                crate::widgets::ask(row, &question, move || {
                    let Some(connections) = weak.upgrade() else { return };
                    let Some(app) = connections.app() else { return };
                    kontofux_app::bank_connections::forget_credentials(app.core(), id);
                    connections.rebuild(Some(id));
                });
            });
            group.add(&forget);
        }
        group
    }

    /// "Remember PIN": on remembers the next PIN the bank accepts, off
    /// deletes a stored PIN right away.
    fn pin_group(self: &Rc<Self>, id: u64, status: PinStatus, plugin: bool) -> adw::PreferencesGroup {
        let texts = secret_group_texts(plugin);
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&texts.title);
        group.set_plain_description(&texts.description);
        let row = plain_text::switch_row(&texts.remember);
        row.set_use_underline(true);
        row.set_subtitle(&secret_status_text(status, plugin));
        row.set_active(status != PinStatus::Off);
        group.add(&row);
        let weak = Rc::downgrade(self);
        row.connect_active_notify(move |row| {
            let Some(app) = weak.upgrade().and_then(|connections| connections.app()) else { return };
            let change = if row.is_active() { PinChange::Remember } else { PinChange::Forget };
            // Saved only if it changed something.
            let outcome = app.core().try_mutate(Change::Hidden, |database| {
                let changed = database.change_pin_storage(id, change) == Some(true);
                let text =
                    database.bank_connection(id).map(|connection| secret_status_text((&connection.pin).into(), plugin));
                if changed {
                    Ok(text)
                } else {
                    Err(text)
                }
            });
            let Some(Ok(text) | Err(text)) = outcome else { return };
            if let Some(text) = text {
                row.set_subtitle(&text);
            }
        });
        group
    }

    // -- Synchronization ---------------------------------------------------------

    /// Synchronizes the connection's accounts (from `history_from` on, if
    /// given) and shows the new sync times.
    async fn synchronize(self: &Rc<Self>, id: u64, history_from: Option<Date>) {
        let Some(window) = self.app().and_then(|app| app.active_window()).and_downcast::<KontofuxWindow>() else {
            return;
        };
        crate::bank_sync::synchronize(&window, SyncScope::Connection(id), history_from).await;
        if self.connection(id).is_some() {
            self.rebuild(Some(id));
        }
    }

    /// Asks from which day on to fetch transactions, then synchronizes.
    async fn fetch_older(self: &Rc<Self>, id: u64) {
        let today = kontofux_app::dates::today();
        let first_day = DateRow::new(&first_day_label(), first_day_rules(), "");
        first_day.set_date(Some(today.add_days(-HISTORY_PRESELECTION_DAYS)));
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Fetch Older Transactions")),
            Some(&gettext(
                "Choose the first day to fetch transactions for. Banks usually ask for a TAN to send transactions older than 90 days, and many keep them for a limited time only.",
            )),
        );
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("fetch", &gettext("_Fetch"));
        dialog.set_response_appearance("fetch", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("fetch"));
        dialog.set_close_response("cancel");
        first_day.ask_in(&dialog, "fetch");
        if dialog.choose_future(&self.dialog).await != "fetch" {
            return;
        }
        let Some(from) = first_day.date() else { return };
        self.synchronize(id, Some(from.min(today))).await;
    }

    // -- TAN method --------------------------------------------------------------

    async fn change_tan_method(self: &Rc<Self>, id: u64) {
        let Some(connection) = self.connection(id) else {
            return;
        };
        let reference = connection_ref(&connection);
        let Some(result) = self.request(SetupRequest::ReadLogin { connection: reference.clone() }).await else {
            return;
        };
        let login = match result {
            Ok(SetupResponse::Login(login)) => login,
            Ok(_) => return,
            Err(failure) => {
                show_failure(&self.dialog, &gettext("Could Not Read the Login"), &failure);
                return;
            }
        };
        let current = connection.kind.fints().and_then(|settings| settings.tan_method.as_ref()).map(|m| m.function);
        let form = Rc::new(TanMethodForm::new(&login, current));
        let save = action_button(&gettext("_Save"));
        let update = bank_setup::sensitive_while(&form, &save, |form: &TanMethodForm| form.selection().is_some());
        update();
        form.connect_changed(update);
        if !form.has_methods() {
            save.set_visible(false);
        }
        let page = page(&gettext("TAN Method"), &form.widget, Some(&save));
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |button| {
            let (Some(connections), Some(method)) = (weak.upgrade(), form.selection()) else {
                return;
            };
            let button = button.clone();
            let connection = reference.clone();
            glib::spawn_future_local(async move {
                button.set_sensitive(false);
                let request = SetupRequest::SelectTanMethod { connection, method, medium: None };
                let result = connections.request(request).await;
                button.set_sensitive(true);
                match result {
                    Some(Ok(SetupResponse::Login(login))) if login.status == LoginStatus::ChooseTanMedium => {
                        connections.choose_tan_medium(id, login).await;
                    }
                    Some(Ok(SetupResponse::Login(login))) => connections.save_tan_method(id, &login),
                    Some(Ok(_)) | None => {}
                    Some(Err(failure)) => {
                        show_failure(&connections.dialog, &gettext("Could Not Change the TAN Method"), &failure)
                    }
                }
            });
        });
        self.navigation.push(&page);
    }

    /// Lets the user choose the TAN medium of `login`'s method, then saves
    /// both.
    async fn choose_tan_medium(self: &Rc<Self>, id: u64, login: LoginInfo) {
        let Some(result) = self.request(SetupRequest::ListTanMedia { connection: connection_of(&login) }).await else {
            return;
        };
        let media = match kontofux_app::bank_setup::tan_media_of(result) {
            Ok(media) => media,
            Err(failure) => {
                show_failure(&self.dialog, &gettext("Could Not List the TAN Media"), &failure);
                return;
            }
        };
        let Some(method) = login.kind.fints().and_then(|settings| settings.tan_method.as_ref()).map(|m| m.function)
        else {
            return;
        };
        let current = self.connection(id).and_then(|connection| connection.kind.fints()?.tan_medium.clone());
        let form = Rc::new(TanMediumForm::new(&media, current.as_deref()));
        let save = action_button(&gettext("_Save"));
        let update = bank_setup::sensitive_while(&form, &save, |form: &TanMediumForm| form.selection().is_some());
        update();
        form.connect_changed(update);
        let page = page(&gettext("TAN Medium"), &form.widget, Some(&save));
        let weak = Rc::downgrade(self);
        let connection = connection_of(&login);
        save.connect_clicked(move |button| {
            let (Some(connections), Some(medium)) = (weak.upgrade(), form.selection()) else {
                return;
            };
            let button = button.clone();
            let connection = connection.clone();
            glib::spawn_future_local(async move {
                button.set_sensitive(false);
                let request = SetupRequest::SelectTanMethod { connection, method, medium: Some(medium) };
                let result = connections.request(request).await;
                button.set_sensitive(true);
                match result {
                    Some(Ok(SetupResponse::Login(login))) => connections.save_tan_method(id, &login),
                    Some(Ok(_)) | None => {}
                    Some(Err(failure)) => {
                        show_failure(&connections.dialog, &gettext("Could Not Change the TAN Method"), &failure)
                    }
                }
            });
        });
        self.navigation.push(&page);
    }

    /// Keeps the TAN method and medium the backend chose for `login` with
    /// the connection `id`.
    fn save_tan_method(self: &Rc<Self>, id: u64, login: &LoginInfo) {
        let Some(chosen) = login.kind.fints() else {
            return;
        };
        let (method, medium) = (chosen.tan_method.clone(), chosen.tan_medium.clone());
        if let Some(app) = self.app() {
            app.core().mutate(Change::Hidden, |database| database.set_connection_tan_method(id, method, medium));
        }
        self.rebuild(Some(id));
    }

    // -- Accounts ------------------------------------------------------------------

    async fn refresh_accounts(self: &Rc<Self>, id: u64) {
        let Some(connection) = self.connection(id) else {
            return;
        };
        let request = SetupRequest::RefreshAccounts { connection: connection_ref(&connection) };
        let Some(result) = self.request(request).await else {
            return;
        };
        let accounts = match result {
            Ok(SetupResponse::Accounts(accounts)) => accounts,
            Ok(_) => return,
            Err(failure) => {
                let counterpart = Counterpart::of(&connection.kind);
                show_failure_for(&self.dialog, &gettext("Could Not Fetch the Accounts"), &failure, counterpart);
                return;
            }
        };
        let Some(app) = self.app() else {
            return;
        };
        let Some(form) = app
            .with_database(|database| Rc::new(AccountLinkForm::new(database, Some(id), &accounts, &connection.name)))
        else {
            return;
        };
        let apply = action_button(&gettext("_Apply"));
        let group = connection.name.clone();
        let update = {
            let group = group.clone();
            bank_setup::sensitive_while(&form, &apply, move |form: &AccountLinkForm| form.decisions(&group).is_some())
        };
        update();
        form.connect_changed(update);
        let weak = Rc::downgrade(self);
        let form_for_click = Rc::clone(&form);
        let kind = connection.kind.clone();
        let source = connection.name.clone();
        apply.connect_clicked(move |button| {
            let (Some(connections), Some(decisions)) = (weak.upgrade(), form_for_click.decisions(&group)) else {
                return;
            };
            let Some(app) = connections.app() else {
                return;
            };
            // Once, until the questions before switches are answered.
            button.set_sensitive(false);
            let (button, kind, source) = (button.clone(), kind.clone(), source.clone());
            glib::spawn_future_local(async move {
                let confirmed =
                    bank_setup::confirm_switches(&connections.dialog, &app, decisions, &source, &kind).await;
                button.set_sensitive(true);
                let Some(decisions) = confirmed else {
                    return;
                };
                match kontofux_app::source_switch::link_accounts(app.core(), id, &decisions) {
                    Some(Ok(linked)) => {
                        connections.rebuild(Some(id));
                        bank_setup::offer_undo(&app, &linked, &decisions);
                    }
                    Some(Err(error)) => {
                        log::error!("Could not link the accounts: {error}");
                        alert(
                            &connections.dialog,
                            &gettext("Could Not Link the Accounts"),
                            &accounts_not_linked_text(),
                        );
                    }
                    None => {}
                }
            });
        });
        self.navigation.push(&page(&gettext("Accounts"), &form.widget, Some(&apply)));
    }

    // -- Removal -------------------------------------------------------------------

    async fn remove(self: &Rc<Self>, id: u64) {
        let Some(app) = self.app() else { return };
        let unsettled = {
            let session = app.session();
            let connection = session.as_ref().and_then(|session| session.database.bank_connection(id));
            let Some(connection) = connection else { return };
            unsettled_orders(connection)
        };
        let confirm = adw::AlertDialog::new(Some(&gettext("Remove Bank Connection?")), Some(&removal_text(unsettled)));
        confirm.add_response("cancel", &gettext("_Cancel"));
        confirm.add_response("remove", &gettext("_Remove"));
        confirm.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        confirm.set_close_response("cancel");
        confirm.set_default_response(Some("cancel"));
        if confirm.choose_future(&self.dialog).await != "remove" {
            return;
        }
        // The login's backend state goes with the connection: online
        // banking keeps nothing elsewhere.
        if let Some(app) = self.app() {
            app.core().mutate(Change::Ledger, |database| database.remove_bank_connection(id));
        }
        self.rebuild(None);
    }
}
