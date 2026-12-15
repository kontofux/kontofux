/* bank_connections.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The "Bank Connections" dialog: lists the stored connections and, per
// connection, shows bank, login, TAN method and linked accounts, with the
// actions "Change TAN Method", "Refresh Accounts" and "Remove Connection",
// and the "Remember PIN" switch (turning it off forgets a stored PIN).
//
// An `AdwDialog` with an `AdwNavigationView` (list → details → forms).
// Every change is stored in the database right away and saved; the
// banking backend is asked through `bank_service::setup` (its state is
// stored by the bank service). Removing a connection keeps the accounts
// and their transactions; only the links and the backend's login go.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_banking::{ConnectionRef, LoginInfo, LoginStatus, SetupRequest, SetupResponse};
use kontofux_banking_app::sync::SyncScope;
use kontofux_core::{BankConnection, ConnectionKind, Date, PinChange, PinStorage, Timestamp};

use crate::application::KontofuxApplication;
use crate::bank_service;
use crate::bank_setup::{
    self, accounts_not_linked_text, action_button, connection_of, page, plain_row, show_failure, AccountLinkForm,
    TanMediumForm, TanMethodForm,
};
use crate::iban_text;
use crate::plain_text::{self, PlainDescriptionExt, PlainTitleExt};
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::iban_text::{IbanText, Piece};

/// How far back "Fetch Older Transactions" suggests to go, in days.
const HISTORY_PRESELECTION_DAYS: i64 = 365;

/// The dialog's state.
struct Connections {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: adw::Dialog,
    navigation: adw::NavigationView,
    busy: Cell<bool>,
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
    let connections =
        Rc::new(Connections { app: app.downgrade(), dialog: dialog.clone(), navigation, busy: Cell::new(false) });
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

/// Whether a connection's PIN is remembered, without the PIN itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinStatus {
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
struct ConnectionInfo {
    id: u64,
    name: String,
    kind: ConnectionKind,
    backend_ref: Option<String>,
    last_sync: Option<Timestamp>,
    pin: PinStatus,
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
fn pin_status_text(status: PinStatus) -> String {
    match status {
        PinStatus::Off => gettext("The PIN is asked for every time."),
        PinStatus::Pending => gettext("The next PIN your bank accepts is stored."),
        PinStatus::Stored => gettext("The PIN is stored in the encrypted database. Turn off to forget it."),
    }
}

/// "Bank code · login name" for a connection.
fn connection_subtitle(connection: &ConnectionInfo) -> String {
    let ConnectionKind::FinTsPinTan(settings) = &connection.kind;
    format!("{} · {}", settings.bank_code, settings.user_id)
}

fn connection_ref(connection: &ConnectionInfo) -> ConnectionRef {
    ConnectionRef { kind: connection.kind.clone(), backend_ref: connection.backend_ref.clone() }
}

impl Connections {
    fn app(&self) -> Option<KontofuxApplication> {
        self.app.upgrade()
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
        let result = bank_service::setup(&app, request).await;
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
                let row = plain_row(&connection.name, Some(&connection_subtitle(connection)));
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
        let ConnectionKind::FinTsPinTan(settings) = &connection.kind;
        let content = adw::PreferencesPage::new();

        let login_group = adw::PreferencesGroup::new();
        login_group.set_plain_title(&gettext("Login"));
        login_group.add(&plain_row(&gettext("Bank Code"), Some(&settings.bank_code)));
        if let Some(bic) = &settings.bic {
            login_group.add(&plain_row(&gettext("BIC"), Some(bic)));
        }
        login_group.add(&plain_row(&gettext("FinTS Server Address"), Some(&settings.server_url)));
        login_group.add(&plain_row(&gettext("Login Name"), Some(&settings.user_id)));
        if let Some(customer_id) = &settings.customer_id {
            login_group.add(&plain_row(&gettext("Customer ID"), Some(customer_id)));
        }
        let last_sync = connection.last_sync.map_or_else(|| gettext("Never"), kontofux_app::dates::format_timestamp);
        login_group.add(&plain_row(&gettext("Last Synchronized"), Some(&last_sync)));
        let method = settings.tan_method.as_ref().map_or_else(
            || gettext("Not chosen"),
            |method| bank_setup::tan_method_label(method.function, method.name.as_deref()),
        );
        login_group.add(&plain_row(&gettext("TAN Method"), Some(&method)));
        if let Some(medium) = &settings.tan_medium {
            login_group.add(&plain_row(&gettext("TAN Medium"), Some(medium)));
        }
        content.add(&login_group);
        content.add(&self.pin_group(id, connection.pin));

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

    /// "Remember PIN": on remembers the next PIN the bank accepts, off
    /// deletes a stored PIN right away.
    fn pin_group(self: &Rc<Self>, id: u64, status: PinStatus) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::new();
        group.set_plain_title(&gettext("PIN"));
        group.set_plain_description(&gettext(
            "A remembered PIN is only as safe as your database password. TANs are never stored.",
        ));
        let row = plain_text::switch_row(&gettext("_Remember PIN"));
        row.set_use_underline(true);
        row.set_subtitle(&pin_status_text(status));
        row.set_active(status != PinStatus::Off);
        group.add(&row);
        let weak = Rc::downgrade(self);
        row.connect_active_notify(move |row| {
            let Some(app) = weak.upgrade().and_then(|connections| connections.app()) else { return };
            let change = if row.is_active() { PinChange::Remember } else { PinChange::Forget };
            // Saved only if it changed something.
            let outcome = app.try_mutate(Change::Hidden, |database| {
                let changed = database.change_pin_storage(id, change) == Some(true);
                let text = database.bank_connection(id).map(|connection| pin_status_text((&connection.pin).into()));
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
        let calendar = gtk::Calendar::new();
        let initial = today.add_days(-HISTORY_PRESELECTION_DAYS);
        if let Some(date) = crate::dates::to_glib(initial) {
            calendar.select_day(&date);
        }
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Fetch Older Transactions")),
            Some(&gettext(
                "Choose the first day to fetch transactions for. Banks usually ask for a TAN to send transactions older than 90 days, and many keep them for a limited time only.",
            )),
        );
        dialog.set_extra_child(Some(&calendar));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("fetch", &gettext("_Fetch"));
        dialog.set_response_appearance("fetch", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("fetch"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(&self.dialog).await != "fetch" {
            return;
        }
        let from = crate::dates::from_glib(&calendar.date()).unwrap_or(today);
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
        let ConnectionKind::FinTsPinTan(settings) = &connection.kind;
        let current = settings.tan_method.as_ref().map(|method| method.function);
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
        let media = match bank_setup::tan_media_of(result) {
            Ok(media) => media,
            Err(failure) => {
                show_failure(&self.dialog, &gettext("Could Not List the TAN Media"), &failure);
                return;
            }
        };
        let ConnectionKind::FinTsPinTan(settings) = &login.kind;
        let Some(method) = settings.tan_method.as_ref().map(|method| method.function) else {
            return;
        };
        let current = self.connection(id).and_then(|connection| {
            let ConnectionKind::FinTsPinTan(settings) = connection.kind;
            settings.tan_medium
        });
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
        let ConnectionKind::FinTsPinTan(chosen) = &login.kind;
        let (method, medium) = (chosen.tan_method.clone(), chosen.tan_medium.clone());
        if let Some(app) = self.app() {
            app.mutate(Change::Hidden, |database| database.set_connection_tan_method(id, method, medium));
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
                show_failure(&self.dialog, &gettext("Could Not Fetch the Accounts"), &failure);
                return;
            }
        };
        let Some(app) = self.app() else {
            return;
        };
        let Some(form) = app.with_database(|database| Rc::new(AccountLinkForm::new(database, Some(id), &accounts)))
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
        apply.connect_clicked(move |_| {
            let (Some(connections), Some(decisions)) = (weak.upgrade(), form_for_click.decisions(&group)) else {
                return;
            };
            let Some(app) = connections.app() else {
                return;
            };
            let link = |database: &mut kontofux_core::Database| {
                let linked = database.link_bank_accounts(id, &decisions)?;
                kontofux_banking_app::reference::preset_all(database, id);
                Ok::<_, kontofux_core::LinkError>(linked)
            };
            match app.try_mutate(Change::Ledger, link) {
                Some(Ok(_)) => {
                    connections.rebuild(Some(id));
                }
                Some(Err(error)) => {
                    log::error!("Could not link the accounts: {error}");
                    alert(&connections.dialog, &gettext("Could Not Link the Accounts"), &accounts_not_linked_text());
                }
                None => {}
            }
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
            app.mutate(Change::Ledger, |database| database.remove_bank_connection(id));
        }
        self.rebuild(None);
    }
}

/// How many orders the backend's record of `connection` still tracks that
/// the app hasn't settled: orders in doubt, accepted ones not taken note
/// of, bank orders Kontofux doesn't know. They go with the connection.
fn unsettled_orders(connection: &BankConnection) -> usize {
    connection.tracked_orders.iter().filter(|order| !connection.settled_orders.contains(&order.entry)).count()
}

/// The question before removing a connection with `unsettled` tracked
/// orders.
fn removal_text(unsettled: usize) -> String {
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
