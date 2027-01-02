/* depot_dialogs.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The dialogs that change a securities account, opened from its Holdings
// tab (see `crate::holdings_view::HoldingsAction`):
//
// - the entry dialog: add or edit a purchase, sale, transfer in or out, or
//   split; of a bank entry only what the bank left open, plus "Don't Count
//   This Entry"; a manual entry can be deleted; its payment can be chosen
//   from the transactions near its date, or its link removed;
// - "Record as Securities Purchase/Sale…" on a transaction: the entry
//   dialog for it, in the securities account the user chooses;
// - Add Security, and Edit Security (with Remove Security for one nothing
//   uses) from a position's detail or the entry dialog's security row;
// - Update Prices (a depot whose prices don't come from the bank);
// - Get Older Movements From Bank.
//
// Each reads what it shows from the session when it opens and writes
// through the validating `Database` mutators when saved; what it decides
// (rows, locks, validation, messages) is in `kontofux_app::depot_edit` and
// `kontofux_app::depot_payments`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking_app::sync::SyncScope;
use kontofux_core::depot::{PaymentLink, SecurityEntry};
use kontofux_core::{Currency, Date, PriceUnit, QuantityKind, Settings, Transaction};

use crate::date_row::DateRow;
use crate::detail_row::detail_row;
use crate::holdings_view::HoldingsAction;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{self, mark_invalid};
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::date_row::{first_day_label, first_day_rules, DateRules};
use kontofux_app::depot_bank_details;
use kontofux_app::depot_edit::{
    self, EntryChoice, EntryContext, EntryExtra, EntryField, EntryForm, EntryPrefill, SecurityField, SecurityForm,
    SecurityUsage, ENTRY_CHOICES,
};
use kontofux_app::depot_payments;

/// How far back "Get Older Movements From Bank" suggests to go, in days.
const HISTORY_PRESELECTION_DAYS: i64 = 365;

/// Carries out what the user asked for on a depot's Holdings tab.
pub(crate) fn handle(window: &KontofuxWindow, action: HoldingsAction) {
    match action {
        HoldingsAction::OpenEntry { account, entry } => EntryDialog::present(window, account, Start::Existing(entry)),
        HoldingsAction::AddEntry { account, security, choice } => {
            let prefill = EntryPrefill::default();
            EntryDialog::present(window, account, Start::New { choice, security, prefill, added_security: false })
        }
        HoldingsAction::Mismatch { account, security, action } => {
            let start =
                window.app().with_database(|database| depot_edit::mismatch_entry(database, account, security, action));
            let Some(start) = start else { return };
            match start {
                Some((choice, prefill)) => {
                    let start = Start::New { choice, security: Some(security), prefill, added_security: false };
                    EntryDialog::present(window, account, start)
                }
                None => window.show_toast(&gettext("The quantities of this position have changed meanwhile.")),
            }
        }
        HoldingsAction::AddSecurity { account } => {
            present_security_dialog(window, window.upcast_ref(), account, None, None)
        }
        HoldingsAction::EditSecurity { account, security } => {
            present_security_dialog(window, window.upcast_ref(), account, Some(security), None)
        }
        HoldingsAction::UpdatePrices { account } => present_prices_dialog(window, account),
        HoldingsAction::OlderMovements { account } => {
            let window = window.clone();
            glib::spawn_future_local(async move { fetch_older_movements(&window, account).await });
        }
        HoldingsAction::SetKind { security, kind } => {
            let result = window.app().core().try_mutate(Change::Ledger, |db| db.set_security_kind(security, kind));
            if let Some(Err(error)) = result {
                window.show_toast(&depot_edit::depot_error_text(error));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------

/// A dialog with Cancel and a suggested `confirm` button around `content`.
fn form_dialog(title: &str, confirm: &str, content: &impl IsA<gtk::Widget>) -> (adw::Dialog, gtk::Button) {
    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(confirm);
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(content));
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(640).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    (dialog, save)
}

/// A label for a form's error, hidden until there is one.
fn error_label() -> gtk::Label {
    let label = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .margin_start(12)
        .margin_end(12)
        .visible(false)
        .accessible_role(gtk::AccessibleRole::Alert)
        .build();
    label.add_css_class("error");
    label
}

fn show_error(label: &gtk::Label, message: &str) {
    label.set_label(message);
    label.set_visible(true);
}

/// A dim label after a row's text (a unit, a computed amount).
fn suffix_label() -> gtk::Label {
    let label = gtk::Label::builder().valign(gtk::Align::Center).build();
    label.add_css_class("dim-label");
    label.add_css_class("numeric");
    label
}

/// Saves when Enter is pressed in `row`.
fn submit_on_enter(row: &adw::EntryRow, button: &gtk::Button) {
    let button = button.downgrade();
    row.connect_entry_activated(move |_| {
        if let Some(button) = button.upgrade() {
            button.emit_clicked();
        }
    });
}

// ---------------------------------------------------------------------------
// The entry dialog
// ---------------------------------------------------------------------------

/// What the entry dialog opens with.
enum Start {
    Existing(u64),
    /// A new entry; `added_security`: its security was added just now for
    /// it (Add Security), and goes again if the entry isn't saved.
    New {
        choice: EntryChoice,
        security: Option<u64>,
        prefill: EntryPrefill,
        added_security: bool,
    },
}

/// A security the entry dialog offers.
#[derive(Clone)]
struct SecurityChoice {
    id: u64,
    label: String,
    quantity_kind: QuantityKind,
}

struct EntryDialog {
    dialog: adw::Dialog,
    window: glib::WeakRef<KontofuxWindow>,
    account_id: u64,
    currency: Currency,
    settings: Settings,
    today: Date,
    original: Option<SecurityEntry>,
    /// The security of each item of `security` (see [`offered_securities`]).
    securities: RefCell<Vec<Option<SecurityChoice>>>,
    security: adw::ComboRow,
    edit_security: gtk::Button,
    kind: adw::ComboRow,
    date: Rc<DateRow>,
    settlement_date: Rc<DateRow>,
    quantity: adw::EntryRow,
    quantity_unit: gtk::Label,
    price: adw::EntryRow,
    price_unit: gtk::Label,
    fees: adw::EntryRow,
    taxes: adw::EntryRow,
    settlement: adw::EntryRow,
    computed: gtk::Label,
    cost: adw::EntryRow,
    split_old: adw::EntryRow,
    split_new: adw::EntryRow,
    note: adw::EntryRow,
    /// The payment as the dialog opened, and as chosen since (shown and
    /// saved only while it goes the way the type needs, see
    /// `depot_payments::effective_payment`), and its amount in minor units.
    original_payment: PaymentLink,
    payment: Cell<PaymentLink>,
    payment_amount: Cell<Option<i64>>,
    payment_text: RefCell<Option<String>>,
    payment_row: adw::ActionRow,
    /// What the dialog offers besides the form, and the "Count This Entry"
    /// switch of a bank entry.
    extra: EntryExtra,
    count: Option<adw::SwitchRow>,
    /// The security Add Security added for this entry, removed again if
    /// the dialog closes unsaved and nothing uses it.
    added_security: Option<u64>,
    saved: Cell<bool>,
    error: gtk::Label,
}

impl EntryDialog {
    fn present(window: &KontofuxWindow, account_id: u64, start: Start) {
        let app = window.app();
        let settings = app.settings();
        let today = kontofux_app::dates::today();
        let (currency, original, securities, payment, payment_amount, payment_text) = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            let Some(account) = database.account(account_id) else { return };
            let original = match &start {
                Start::Existing(id) => match database.security_entry(*id) {
                    Some(entry) => Some(entry.clone()),
                    None => return,
                },
                Start::New { .. } => None,
            };
            let securities = security_choices(database);
            let payment = match (&start, &original) {
                (_, Some(entry)) => entry.payment,
                (Start::New { prefill, .. }, None) => prefill.payment,
                (Start::Existing(_), None) => PaymentLink::Open,
            };
            let payment_amount = payment_amount(database, payment);
            let payment_text =
                payment.transaction().and_then(|id| depot_payments::transaction_text(database, id, settings));
            (account.currency(), original, securities, payment, payment_amount, payment_text)
        };
        let added_security = match &start {
            Start::New { security, added_security: true, .. } => *security,
            _ => None,
        };
        let (choice, form) = match (&start, &original) {
            (Start::Existing(_), Some(entry)) => {
                let kind = securities
                    .iter()
                    .find(|security| security.id == entry.security_id)
                    .map_or(QuantityKind::Units, |security| security.quantity_kind);
                let context =
                    EntryContext::new(currency, kind, price_currency(Some(entry)), settings.number_format(), today);
                (EntryChoice::of(&entry.kind), depot_edit::form_of(entry, &context, settings))
            }
            (Start::New { choice, security, prefill, .. }, _) => {
                (*choice, depot_edit::prefilled_form(*security, prefill, today, settings))
            }
            (Start::Existing(_), None) => return,
        };

        let security = plain_text::combo_row(&gettext("Security"));
        let (securities, chosen) = offered_securities(securities, form.security_id);
        security.set_model(Some(&security_labels(&securities)));
        security.set_enable_search(true);
        security.set_expression(Some(widgets::string_expression()));
        security.set_selected(chosen);
        let edit_security = gtk::Button::from_icon_name("document-edit-symbolic");
        edit_security.add_css_class("flat");
        edit_security.set_valign(gtk::Align::Center);
        edit_security.set_tooltip_text(Some(&gettext("Edit Security")));
        edit_security.update_property(&[gtk::accessible::Property::Label(&gettext("Edit Security"))]);
        security.add_suffix(&edit_security);
        let kind = plain_text::combo_row(&gettext("Type"));
        let kind_labels: Vec<String> = ENTRY_CHOICES.iter().map(|choice| choice.label()).collect();
        let kind_labels: Vec<&str> = kind_labels.iter().map(String::as_str).collect();
        kind.set_model(Some(&gtk::StringList::new(&kind_labels)));
        kind.set_selected(choice.index());

        let (trade_rules, settlement_rules) = depot_edit::date_rules();
        let date = DateRow::new(&gettext("Trade Date"), trade_rules, "");
        let settlement_date = DateRow::new(&gettext("Settlement Date (Optional)"), settlement_rules, "");
        let quantity = plain_text::entry_row(&gettext("Quantity"));
        let quantity_unit = suffix_label();
        quantity.add_suffix(&quantity_unit);
        let price = plain_text::entry_row("");
        let price_unit = suffix_label();
        price.add_suffix(&price_unit);
        let fees = plain_text::entry_row(&gettext("Fees"));
        let taxes = plain_text::entry_row(&gettext("Taxes Withheld"));
        let settlement = plain_text::entry_row("");
        let computed = suffix_label();
        settlement.add_suffix(&computed);
        let cost = plain_text::entry_row(&gettext("Original Cost (Optional)"));
        let split_old = plain_text::entry_row(&gettext("Units Before the Split"));
        let split_new = plain_text::entry_row(&gettext("Units After the Split"));
        let note = plain_text::entry_row(&gettext("Note"));
        for row in [&quantity, &price, &fees, &taxes, &settlement, &cost, &split_old, &split_new] {
            row.set_input_purpose(gtk::InputPurpose::Number);
        }

        let locks = depot_edit::locks(original.as_ref());
        security.set_sensitive(!locks.security);
        kind.set_sensitive(!locks.kind);
        for row in [&date, &settlement_date] {
            row.row.set_sensitive(!locks.dates);
        }
        for row in [&quantity, &split_old, &split_new] {
            row.set_sensitive(!locks.quantity);
        }
        settlement.set_sensitive(!locks.settlement);

        let what = adw::PreferencesGroup::new();
        what.add(&security);
        what.add(&kind);
        date.add_to(&what);
        settlement_date.add_to(&what);
        if let Some(note) = depot_edit::lock_note(locks) {
            what.set_plain_description(&note);
        }
        let figures = adw::PreferencesGroup::new();
        for row in [&quantity, &price, &fees, &taxes, &settlement, &cost, &split_old, &split_new] {
            figures.add(row);
        }
        let more = adw::PreferencesGroup::new();
        let payment_row = plain_text::action_row(&gettext("Payment"), "");
        payment_row.add_css_class("property");
        let change_payment =
            gtk::Button::builder().label(gettext("_Change…")).use_underline(true).valign(gtk::Align::Center).build();
        change_payment.update_property(&[gtk::accessible::Property::Label(&gettext("Change Payment"))]);
        payment_row.add_suffix(&change_payment);
        payment_row.set_activatable_widget(Some(&change_payment));
        more.add(&payment_row);
        more.add(&note);
        let error = error_label();
        let page = adw::PreferencesPage::new();
        page.add(&what);
        page.add(&figures);
        page.add(&more);

        let said = original.as_ref().map(|entry| depot_bank_details::movement_rows(entry, settings));
        if let Some(said) = said.filter(|said| !said.is_empty()) {
            let group = plain_text::preferences_group(&gettext("From the Bank"), "");
            let rows = widgets::boxed_list();
            said.iter().for_each(|texts| rows.append(&detail_row(texts, &[])));
            group.add(&rows);
            page.add(&group);
        }

        let extra = depot_edit::entry_extra(original.as_ref());
        let extra_group = adw::PreferencesGroup::new();
        let mut count = None;
        let delete_button = match extra {
            EntryExtra::Count { counted } => {
                let row = plain_text::switch_row(&gettext("Count This Entry"));
                row.set_subtitle(&gettext(
                    "An entry that doesn’t count is left out of the position’s quantity, cost and gains.",
                ));
                row.set_active(counted);
                extra_group.add(&row);
                count = Some(row);
                None
            }
            EntryExtra::Delete => {
                let row = plain_text::button_row(&gettext("Delete Entry"));
                row.add_css_class("destructive-action");
                Some(row)
            }
            EntryExtra::Reversed => {
                extra_group.set_plain_description(&gettext("Your bank reversed this entry, so it doesn’t count."));
                None
            }
            EntryExtra::None => None,
        };
        if let Some(button) = &delete_button {
            extra_group.add(button);
        }
        if extra != EntryExtra::None {
            page.add(&extra_group);
        }

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&page);
        content.append(&error);
        error.set_margin_bottom(12);
        let editing = original.is_some();
        let (dialog, save) = form_dialog(&depot_edit::entry_dialog_title(choice, editing), &gettext("_Save"), &content);
        page.set_vexpand(true);

        let view = Rc::new(EntryDialog {
            dialog,
            window: window.downgrade(),
            account_id,
            currency,
            settings,
            today,
            original,
            securities: RefCell::new(securities),
            security,
            edit_security,
            kind,
            date,
            settlement_date,
            quantity,
            quantity_unit,
            price,
            price_unit,
            fees,
            taxes,
            settlement,
            computed,
            cost,
            split_old,
            split_new,
            note,
            original_payment: payment,
            payment: Cell::new(payment),
            payment_amount: Cell::new(payment_amount),
            payment_text: RefCell::new(payment_text),
            payment_row,
            extra,
            count,
            added_security,
            saved: Cell::new(false),
            error,
        });
        view.fill(&form);
        view.refresh();
        view.connect(&save, delete_button.as_ref());
        let weak = Rc::downgrade(&view);
        change_payment.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.present_payment_picker();
            }
        });
        // The rows' handlers hold the view weakly; the dialog keeps it
        // until it closes.
        let keep = RefCell::new(Some(Rc::clone(&view)));
        view.dialog.connect_closed(move |_| {
            if let Some(view) = keep.take() {
                view.remove_unsaved_security();
            }
        });
        view.dialog.present(Some(window));
        if locks.dates {
            view.price.grab_focus();
        } else {
            view.date.row.grab_focus();
        }
    }

    fn entry_rows(&self) -> [&adw::EntryRow; 11] {
        [
            &self.date.row,
            &self.settlement_date.row,
            &self.quantity,
            &self.price,
            &self.fees,
            &self.taxes,
            &self.settlement,
            &self.cost,
            &self.split_old,
            &self.split_new,
            &self.note,
        ]
    }

    fn fill(&self, form: &EntryForm) {
        self.date.set_date(form.date.day());
        self.settlement_date.set_date(form.settlement_date.day());
        self.quantity.set_text(&form.quantity);
        self.price.set_text(&form.price);
        self.fees.set_text(&form.fees);
        self.taxes.set_text(&form.taxes);
        self.settlement.set_text(&form.settlement);
        self.cost.set_text(&form.cost);
        self.split_old.set_text(&form.split_old);
        self.split_new.set_text(&form.split_new);
        self.note.set_text(&form.note);
    }

    fn form(&self) -> EntryForm {
        EntryForm {
            security_id: self.selected_security().map(|security| security.id),
            date: self.date.entered(),
            settlement_date: self.settlement_date.entered(),
            quantity: self.quantity.text().to_string(),
            price: self.price.text().to_string(),
            fees: self.fees.text().to_string(),
            taxes: self.taxes.text().to_string(),
            settlement: self.settlement.text().to_string(),
            cost: self.cost.text().to_string(),
            split_old: self.split_old.text().to_string(),
            split_new: self.split_new.text().to_string(),
            note: self.note.text().to_string(),
        }
    }

    fn selected_security(&self) -> Option<SecurityChoice> {
        self.securities.borrow().get(self.security.selected() as usize).cloned().flatten()
    }

    /// Offers `securities`, with the one with the id `chosen` selected.
    fn offer_securities(&self, securities: Vec<SecurityChoice>, chosen: Option<u64>) {
        let (offered, selected) = offered_securities(securities, chosen);
        let labels = security_labels(&offered);
        self.securities.replace(offered);
        self.security.set_model(Some(&labels));
        self.security.set_selected(selected);
    }

    /// Offers the securities as they are now (Edit Security changed or
    /// removed one), keeping the one chosen if it is still there.
    fn reload_securities(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(securities) = window.app().session().as_ref().map(|session| security_choices(&session.database))
        else {
            return;
        };
        let chosen = self.selected_security().map(|security| security.id);
        self.offer_securities(securities, chosen);
        self.refresh();
    }

    /// Edit Security for the security chosen.
    fn present_edit_security(self: &Rc<Self>) {
        let (Some(window), Some(security)) = (self.window.upgrade(), self.selected_security()) else { return };
        let weak = Rc::downgrade(self);
        let on_changed: SecurityChanged = Rc::new(move || {
            if let Some(view) = weak.upgrade() {
                view.reload_securities();
            }
        });
        present_security_dialog(
            &window,
            self.dialog.upcast_ref(),
            self.account_id,
            Some(security.id),
            Some(on_changed),
        );
    }

    fn choice(&self) -> EntryChoice {
        EntryChoice::from_index(self.kind.selected())
    }

    fn context(&self) -> EntryContext {
        let kind = self.selected_security().map_or(QuantityKind::Units, |security| security.quantity_kind);
        EntryContext::new(
            self.currency,
            kind,
            price_currency(self.original.as_ref()),
            self.settings.number_format(),
            self.today,
        )
    }

    /// Shows the rows, titles and units of the chosen kind and security,
    /// and the computed settlement.
    fn refresh(&self) {
        let choice = self.choice();
        let rows = depot_edit::entry_rows(choice);
        self.quantity.set_visible(rows.quantity);
        self.price.set_visible(rows.price);
        self.fees.set_visible(rows.fees);
        self.taxes.set_visible(rows.taxes);
        self.settlement.set_visible(rows.settlement);
        self.cost.set_visible(rows.cost);
        self.split_old.set_visible(rows.split);
        self.split_new.set_visible(rows.split);
        let context = self.context();
        self.quantity_unit.set_label(&depot_edit::quantity_unit(context.quantity_kind));
        self.price.set_title(&depot_edit::price_title(context.quantity_kind));
        self.price_unit.set_label(&depot_edit::price_unit_text(context.price_unit));
        self.settlement.set_title(&depot_edit::settlement_title(choice));
        self.dialog.set_title(&depot_edit::entry_dialog_title(choice, self.original.is_some()));
        self.edit_security.set_sensitive(self.selected_security().is_some());
        self.payment_row.set_visible(depot_payments::payment_direction(choice).is_some());
        self.show_payment();
        self.refresh_computed();
    }

    /// The payment shown and saved: the one chosen, if it goes the way the
    /// type chosen needs.
    fn effective_payment(&self) -> PaymentLink {
        depot_payments::effective_payment(self.payment.get(), self.payment_amount.get(), self.choice())
    }

    /// Shows the payment.
    fn show_payment(&self) {
        let payment = self.effective_payment();
        let text = payment.transaction().and(self.payment_text.borrow().clone());
        let row = depot_payments::payment_row(payment, text);
        self.payment_row.set_subtitle(&row.subtitle);
    }

    /// Chooses `payment` and shows it.
    fn set_payment(&self, payment: PaymentLink) {
        let (amount, text) = self
            .window
            .upgrade()
            .and_then(|window| {
                let app = window.app();
                let session = app.session();
                let database = &session.as_ref()?.database;
                let text =
                    payment.transaction().and_then(|id| depot_payments::transaction_text(database, id, self.settings));
                Some((payment_amount(database, payment), text))
            })
            .unwrap_or_default();
        self.payment.set(payment);
        self.payment_amount.set(amount);
        self.payment_text.replace(text);
        self.show_payment();
    }

    /// Removes the security Add Security added for this entry if the
    /// entry wasn't saved and nothing else uses it (it would show
    /// nowhere), and says so.
    fn remove_unsaved_security(&self) {
        let (Some(security), Some(window)) = (self.added_security, self.window.upgrade()) else { return };
        if self.saved.get() {
            return;
        }
        let name = window
            .app()
            .session()
            .as_ref()
            .and_then(|session| session.database.security(security).map(|security| security.name.clone()));
        let removed = window.app().core().try_mutate(Change::Ledger, |db| db.remove_security(security));
        if let (Some(Ok(())), Some(name)) = (removed, name) {
            // Translators: {name} is a security's name.
            window.show_toast(
                &gettext("“{name}” wasn’t added: a security needs an entry, such as its purchase.")
                    .replace("{name}", &name),
            );
        }
    }

    /// "Change…": the transactions near the entry's date whose amount goes
    /// the right way and that pay for no other entry, and "Remove Link".
    fn present_payment_picker(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(direction) = depot_payments::payment_direction(self.choice()) else { return };
        let day = depot_payments::payment_day(&self.form(), self.today);
        let current = self.effective_payment();
        let candidates: Vec<(u64, String, String)> = {
            let app = window.app();
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            let entry = self.original.as_ref().map(|entry| entry.id);
            let ids = database.payment_candidates(self.account_id, entry, day, direction);
            let wanted: HashSet<u64> = ids.iter().copied().collect();
            let found: HashMap<u64, &Transaction> =
                database.transactions_with_ids(&wanted).map(|transaction| (transaction.id, transaction)).collect();
            ids.into_iter()
                .filter_map(|id| {
                    let transaction = found.get(&id)?;
                    let text = depot_payments::transaction_line(database, transaction, self.settings);
                    Some((id, depot_payments::transaction_title(transaction), text))
                })
                .collect()
        };

        let group = adw::PreferencesGroup::new();
        let page = adw::PreferencesPage::new();
        page.add(&group);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&page));
        let picker =
            adw::Dialog::builder().title(gettext("Choose Payment")).content_width(460).content_height(560).build();
        picker.set_child(Some(&toolbar));
        if candidates.is_empty() {
            let row = plain_text::action_row(&depot_payments::no_candidates_text(day), "");
            row.add_css_class("dim-label");
            group.add(&row);
        }
        for (id, title, text) in candidates {
            let row = plain_text::action_row(&title, &text);
            row.set_activatable(true);
            if current.transaction() == Some(id) {
                let chosen = gtk::Image::from_icon_name("object-select-symbolic");
                chosen.update_property(&[gtk::accessible::Property::Label(&gettext("Linked"))]);
                row.add_suffix(&chosen);
            }
            let (weak, dialog) = (Rc::downgrade(self), picker.downgrade());
            row.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.set_payment(PaymentLink::Chosen(id));
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            });
            group.add(&row);
        }
        if depot_payments::payment_row(current, None).can_remove {
            let remove = plain_text::button_row(&gettext("Remove Link"));
            remove.add_css_class("destructive-action");
            let removing = adw::PreferencesGroup::new();
            removing.add(&remove);
            page.add(&removing);
            let (weak, dialog) = (Rc::downgrade(self), picker.downgrade());
            remove.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.set_payment(depot_payments::removed_payment(view.original_payment));
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            });
        }
        picker.present(Some(&self.dialog));
    }

    fn refresh_computed(&self) {
        let computed = depot_edit::computed_settlement(self.choice(), &self.form(), &self.context());
        self.computed.set_label(&depot_edit::computed_text(computed, self.settings));
    }

    fn connect(self: &Rc<Self>, save: &gtk::Button, delete_button: Option<&adw::ButtonRow>) {
        for row in [&self.security, &self.kind] {
            let weak = Rc::downgrade(self);
            row.connect_selected_notify(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.refresh();
                }
            });
        }
        for row in [&self.quantity, &self.price, &self.fees, &self.taxes] {
            let weak = Rc::downgrade(self);
            row.connect_changed(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.refresh_computed();
                }
            });
        }
        for row in self.entry_rows() {
            submit_on_enter(row, save);
        }
        let weak = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.save();
            }
        });
        let weak = Rc::downgrade(self);
        self.edit_security.connect_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.present_edit_security();
            }
        });
        if let Some(button) = delete_button {
            let weak = Rc::downgrade(self);
            button.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.confirm_delete();
                }
            });
        }
    }

    /// The row of `field`.
    fn row_of(&self, field: EntryField) -> &gtk::Widget {
        match field {
            EntryField::Security => self.security.upcast_ref(),
            EntryField::Date => self.date.row.upcast_ref(),
            EntryField::SettlementDate => self.settlement_date.row.upcast_ref(),
            EntryField::Quantity => self.quantity.upcast_ref(),
            EntryField::Price => self.price.upcast_ref(),
            EntryField::Fees => self.fees.upcast_ref(),
            EntryField::Taxes => self.taxes.upcast_ref(),
            EntryField::Settlement => self.settlement.upcast_ref(),
            EntryField::Cost => self.cost.upcast_ref(),
            EntryField::Split => self.split_new.upcast_ref(),
            EntryField::Note => self.note.upcast_ref(),
        }
    }

    fn report(&self, field: Option<EntryField>, message: &str) {
        show_error(&self.error, message);
        if let Some(field) = field {
            let row = self.row_of(field);
            mark_invalid(row, true);
            row.grab_focus();
        }
    }

    fn save(&self) {
        let Some(window) = self.window.upgrade() else { return };
        self.error.set_visible(false);
        mark_invalid(&self.security, false);
        for row in self.entry_rows() {
            mark_invalid(row, false);
        }
        let draft = match depot_edit::entry_draft(
            self.choice(),
            &self.form(),
            &self.context(),
            self.original.as_ref(),
            self.effective_payment(),
        ) {
            Ok(draft) => draft,
            Err(error) => {
                self.report(Some(error.field), &error.message);
                return;
            }
        };
        let account_id = self.account_id;
        let original = self.original.as_ref().map(|entry| entry.id);
        let counted =
            depot_edit::counted_change(self.extra, self.count.as_ref().is_some_and(adw::SwitchRow::is_active));
        let result = window.app().core().try_mutate(Change::Ledger, move |db| match (original, counted) {
            (Some(id), Some(counted)) => db.update_security_entry_counted(id, draft, counted),
            (Some(id), None) => db.update_security_entry(id, draft),
            (None, _) => db.add_security_entry(account_id, draft).map(|_| ()),
        });
        match result {
            Some(Ok(())) => {
                self.saved.set(true);
                self.dialog.close();
                match counted {
                    Some(true) => window.show_toast(&gettext("The entry counts again")),
                    Some(false) => window.show_toast(&gettext("The entry no longer counts")),
                    None => {}
                }
            }
            Some(Err(error)) => self.report(depot_edit::depot_error_field(error), &depot_edit::depot_error_text(error)),
            None => {
                self.dialog.close();
            }
        }
    }

    fn confirm_delete(self: &Rc<Self>) {
        let alert = adw::AlertDialog::new(
            Some(&gettext("Delete Entry?")),
            Some(&gettext("The position’s quantity, cost and gains are computed without it.")),
        );
        alert.add_response("cancel", &gettext("_Cancel"));
        alert.add_response("delete", &gettext("_Delete"));
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        alert.connect_response(Some("delete"), move |_, _| {
            if let Some(view) = weak.upgrade() {
                view.delete();
            }
        });
        alert.present(Some(&self.dialog));
    }

    fn delete(&self) {
        let (Some(window), Some(entry)) = (self.window.upgrade(), self.original.as_ref()) else { return };
        let id = entry.id;
        match window.app().core().mutate_with_undo(Change::Ledger, |db| db.remove_security_entry(id)) {
            Some(Ok(((), token))) => {
                self.dialog.close();
                window.show_undo_toast(&gettext("Entry deleted"), token);
            }
            Some(Err(error)) => self.report(None, &depot_edit::depot_error_text(error)),
            None => {
                self.dialog.close();
            }
        }
    }
}

/// The securities the entry dialog offers, by label.
fn security_choices(database: &kontofux_core::Database) -> Vec<SecurityChoice> {
    let mut securities: Vec<SecurityChoice> = database
        .securities()
        .iter()
        .map(|security| SecurityChoice {
            id: security.id,
            label: match (&security.isin, &security.wkn) {
                (Some(isin), _) => format!("{} ({})", security.name, isin.as_str()),
                (None, Some(wkn)) => format!("{} ({})", security.name, wkn.as_str()),
                (None, None) => security.name.clone(),
            },
            quantity_kind: security.quantity_kind,
        })
        .collect();
    securities.sort_by_key(|choice| choice.label.to_lowercase());
    securities
}

/// The items the entry dialog offers for `securities`, and the position of the
/// one with the id `chosen`. If that isn't among them, or none is chosen, a
/// first item without a security asks to choose one: a combo row always has an
/// item selected, and an entry must not go to whichever security is first.
fn offered_securities(securities: Vec<SecurityChoice>, chosen: Option<u64>) -> (Vec<Option<SecurityChoice>>, u32) {
    let position = chosen.and_then(|id| securities.iter().position(|security| security.id == id));
    let choose = position.is_none().then_some(None);
    let offered = choose.into_iter().chain(securities.into_iter().map(Some)).collect();
    (offered, position.unwrap_or(0) as u32)
}

fn security_labels(securities: &[Option<SecurityChoice>]) -> gtk::StringList {
    // Translators: in place of the security an entry of a securities account
    // is for.
    let choose = gettext("Choose a Security");
    let labels: Vec<&str> =
        securities.iter().map(|security| security.as_ref().map_or(&*choose, |security| &security.label)).collect();
    gtk::StringList::new(&labels)
}

/// "Record as Securities Purchase/Sale…" for the transaction
/// `transaction_id`: the entry dialog for it, in the securities account it
/// was paid from, or the one the user chooses.
pub(crate) fn record_transaction(window: &KontofuxWindow, transaction_id: u64) {
    let (depots, names, account) = {
        let app = window.app();
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        let Some(transaction) = database.transaction(transaction_id) else { return };
        let depots: Vec<(u64, Option<u64>)> = database
            .account_groups
            .iter()
            .flat_map(|group| &group.accounts)
            .filter(|account| account.account_type == kontofux_core::AccountType::Depot)
            .map(|account| (account.id, database.reference_account(account.id).map(|reference| reference.id)))
            .collect();
        let names: Vec<(u64, String)> = database
            .account_groups
            .iter()
            .flat_map(|group| &group.accounts)
            .filter(|account| account.account_type == kontofux_core::AccountType::Depot)
            .map(|account| (account.id, account.name.clone()))
            .collect();
        (depots, names, transaction.account_id)
    };
    match depot_payments::record_depots(&depots, account)[..] {
        [] => {}
        [depot] => record_transaction_in(window, depot, transaction_id),
        ref choices => {
            let alert = adw::AlertDialog::new(
                Some(&gettext("Record in Which Securities Account?")),
                Some(&gettext("The entry is added to the securities account you choose, linked to this payment.")),
            );
            alert.add_response("cancel", &gettext("_Cancel"));
            for &depot in choices {
                let name = names.iter().find(|(id, _)| *id == depot).map_or("", |(_, name)| name.as_str());
                alert.add_response(&format!("depot-{depot}"), &depot_response_label(name));
            }
            alert.set_close_response("cancel");
            let weak = window.downgrade();
            alert.connect_response(None, move |_, response| {
                let depot = response.strip_prefix("depot-").and_then(|id| id.parse::<u64>().ok());
                if let (Some(window), Some(depot)) = (weak.upgrade(), depot) {
                    record_transaction_in(&window, depot, transaction_id);
                }
            });
            alert.present(Some(window));
        }
    }
}

/// The entry dialog for the transaction `transaction_id` recorded in the
/// securities account `account_id`.
pub(crate) fn record_transaction_in(window: &KontofuxWindow, account_id: u64, transaction_id: u64) {
    let start = {
        let app = window.app();
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        let (Some(transaction), Some(account)) = (database.transaction(transaction_id), database.account(account_id))
        else {
            return;
        };
        if database.securities().is_empty() {
            None
        } else {
            Some(depot_payments::record_start(transaction, account.currency()))
        }
    };
    match start {
        Some((choice, prefill)) => EntryDialog::present(
            window,
            account_id,
            Start::New { choice, security: None, prefill, added_security: false },
        ),
        None => window.show_toast(&gettext(
            "Add the security first: on the securities account’s Holdings tab, choose Add Security.",
        )),
    }
}

/// The amount of the transaction `payment` links, in minor units.
fn payment_amount(database: &kontofux_core::Database, payment: PaymentLink) -> Option<i64> {
    payment.transaction().and_then(|id| database.transaction(id)).map(|transaction| transaction.amount.minor())
}

/// The currency of an entry's price per unit, if it has one (a bank's
/// price may be in another currency than the depot's).
fn price_currency(entry: Option<&SecurityEntry>) -> Option<Currency> {
    match &entry?.kind {
        kontofux_core::depot::EntryKind::Buy(trade) | kontofux_core::depot::EntryKind::Sell(trade) => {
            match trade.price?.unit {
                PriceUnit::PerUnit(currency) => Some(currency),
                PriceUnit::PercentOfFace => None,
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Add Security, Edit Security
// ---------------------------------------------------------------------------

/// Called after Edit Security changed or removed its security.
type SecurityChanged = Rc<dyn Fn()>;

/// Add Security (`editing` `None`), then the entry dialog for its first
/// purchase; or Edit Security for the security `editing`, over `parent`,
/// calling `on_changed` once it is saved or removed. A security in use
/// keeps its currency and quantity kind, one the bank reports what syncs
/// find it by; one nothing uses can be removed.
fn present_security_dialog(
    window: &KontofuxWindow,
    parent: &gtk::Widget,
    account_id: u64,
    editing: Option<u64>,
    on_changed: Option<SecurityChanged>,
) {
    let (currency, original) = {
        let app = window.app();
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        let Some(account) = database.account(account_id) else { return };
        let original = match editing {
            Some(id) => match database.security(id) {
                Some(security) => {
                    let usage =
                        SecurityUsage { in_use: database.security_in_use(id), locks: database.security_locks(id) };
                    Some((security.clone(), usage))
                }
                None => return,
            },
            None => None,
        };
        (account.currency(), original)
    };
    let rows = depot_edit::security_rows(original.as_ref().map(|(_, usage)| *usage));
    let name = plain_text::entry_row(&gettext("Name"));
    let isin = plain_text::entry_row(&gettext("ISIN (Optional)"));
    let wkn = plain_text::entry_row(&gettext("WKN (Optional)"));
    let currency_row = plain_text::entry_row(&gettext("Currency"));
    let nominal = plain_text::switch_row(&gettext("Held as Nominal Amount"));
    nominal.set_subtitle(&gettext("For bonds: the quantity is an amount of money and the price is in percent."));
    let kind = plain_text::combo_row(&gettext("Security Type"));
    let kinds = gtk::StringList::new(&[]);
    let form = match &original {
        Some((security, _)) => depot_edit::security_form_of(security, currency),
        None => SecurityForm { currency: currency.as_str().to_string(), ..SecurityForm::default() },
    };
    for label in depot_edit::kind_choices(&form.name) {
        kinds.append(&label);
    }
    kind.set_model(Some(&kinds));
    name.set_text(&form.name);
    isin.set_text(&form.isin);
    wkn.set_text(&form.wkn);
    currency_row.set_text(&form.currency);
    nominal.set_active(form.nominal);
    kind.set_selected(form.kind);
    name.set_sensitive(rows.name);
    isin.set_sensitive(rows.isin);
    wkn.set_sensitive(rows.wkn);
    currency_row.set_sensitive(rows.held);
    nominal.set_sensitive(rows.held);
    let group = adw::PreferencesGroup::new();
    group.set_plain_description(&rows.description);
    for row in [name.upcast_ref::<gtk::Widget>(), isin.upcast_ref(), wkn.upcast_ref(), currency_row.upcast_ref()] {
        group.add(row);
    }
    group.add(&nominal);
    group.add(&kind);
    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);
    page.add(&group);
    let remove = rows.remove.then(|| {
        let row = plain_text::button_row(&gettext("Remove Security"));
        row.add_css_class("destructive-action");
        let remove_group = adw::PreferencesGroup::new();
        remove_group.set_plain_description(&gettext("No entry or price uses this security."));
        remove_group.add(&row);
        page.add(&remove_group);
        row
    });
    let error = error_label();
    error.set_margin_bottom(12);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&page);
    content.append(&error);
    let (title, confirm) = match editing {
        Some(_) => (gettext("Edit Security"), gettext("_Save")),
        None => (gettext("Add Security"), gettext("_Add")),
    };
    let (dialog, save) = form_dialog(&title, &confirm, &content);

    // The Automatic choice names the guess for the name typed.
    let weak_kinds = kinds.downgrade();
    name.connect_changed(move |row| {
        if let Some(kinds) = weak_kinds.upgrade() {
            let automatic = depot_edit::kind_choices(&row.text()).swap_remove(0);
            kinds.splice(0, 1, &[automatic.as_str()]);
        }
    });
    for row in [&name, &isin, &wkn, &currency_row] {
        submit_on_enter(row, &save);
    }
    if let (Some(row), Some((security, _))) = (&remove, &original) {
        let (weak_dialog, weak_window) = (dialog.downgrade(), window.downgrade());
        let (id, security_name, on_changed) = (security.id, security.name.clone(), on_changed.clone());
        row.connect_activated(move |_| {
            let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
            confirm_remove_security(&window, &dialog, id, &security_name, on_changed.clone());
        });
    }
    let weak_dialog = dialog.downgrade();
    let weak_window = window.downgrade();
    let widgets = (name.clone(), isin, wkn, currency_row, nominal, kind.clone());
    save.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        let (name, isin, wkn, currency_row, nominal, kind) = &widgets;
        error.set_visible(false);
        for row in [name, isin, wkn, currency_row] {
            mark_invalid(row, false);
        }
        let form = SecurityForm {
            name: name.text().to_string(),
            isin: isin.text().to_string(),
            wkn: wkn.text().to_string(),
            currency: currency_row.text().to_string(),
            nominal: nominal.is_active(),
            kind: kind.selected(),
        };
        let row_of = |field| match field {
            SecurityField::Name => name,
            SecurityField::Isin => isin,
            SecurityField::Wkn => wkn,
            SecurityField::Currency => currency_row,
        };
        let report_form = |problem: depot_edit::FieldError<SecurityField>| {
            show_error(&error, &problem.message);
            mark_invalid(row_of(problem.field), true);
            row_of(problem.field).grab_focus();
        };
        let (draft, kind_choice) = match &original {
            Some((security, usage)) => match depot_edit::security_edit(&form, security, currency, *usage) {
                Ok(edit) => (edit.draft, edit.kind),
                Err(problem) => return report_form(problem),
            },
            None => match depot_edit::security_draft(&form, currency) {
                Ok(draft) => (draft, None),
                Err(problem) => return report_form(problem),
            },
        };
        let own_id = original.as_ref().map(|(security, _)| security.id);
        let taken = window.app().session().as_ref().and_then(|session| {
            let (taken, other) = session.database.security_taken_by(&draft, own_id)?;
            Some(depot_edit::taken_error(taken, &other.name))
        });
        if let Some(problem) = taken {
            return report_form(problem);
        }
        let result = match own_id {
            Some(id) => window
                .app()
                .core()
                .try_mutate(Change::Ledger, |db| {
                    db.update_security(id, draft)?;
                    match kind_choice {
                        Some(kind) => db.set_security_kind(id, kind),
                        None => Ok(()),
                    }
                })
                .map(|result| result.map(|()| None)),
            None => window
                .app()
                .core()
                .try_mutate(Change::Ledger, |db| db.add_security(draft))
                .map(|result| result.map(Some)),
        };
        match result {
            Some(Ok(added)) => {
                dialog.close();
                if let Some(on_changed) = &on_changed {
                    on_changed();
                }
                // A security shows in the depot once it has an entry.
                if let Some(security) = added {
                    let prefill = EntryPrefill::default();
                    let start = Start::New {
                        choice: EntryChoice::Buy,
                        security: Some(security),
                        prefill,
                        added_security: true,
                    };
                    EntryDialog::present(&window, account_id, start);
                }
            }
            Some(Err(problem)) => {
                show_error(&error, &depot_edit::depot_error_text(problem));
                let row = row_of(depot_edit::security_error_field(problem));
                mark_invalid(row, true);
            }
            None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(parent));
    if rows.name {
        name.grab_focus();
    } else {
        kind.grab_focus();
    }
}

/// Asks whether to remove the security `id` (named `name`), which nothing
/// uses, and then removes it, with Undo.
fn confirm_remove_security(
    window: &KontofuxWindow,
    dialog: &adw::Dialog,
    id: u64,
    name: &str,
    on_changed: Option<SecurityChanged>,
) {
    let alert = adw::AlertDialog::new(
        Some(&gettext("Remove Security?")),
        // Translators: {name} is a security's name.
        Some(&gettext("“{name}” is no longer offered for entries in any securities account.").replace("{name}", name)),
    );
    alert.add_response("cancel", &gettext("_Cancel"));
    alert.add_response("remove", &gettext("_Remove"));
    alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    let (weak_dialog, weak_window) = (dialog.downgrade(), window.downgrade());
    alert.connect_response(Some("remove"), move |_, _| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        match window.app().core().mutate_with_undo(Change::Ledger, |db| db.remove_security(id)) {
            Some(Ok(((), token))) => {
                dialog.close();
                if let Some(on_changed) = &on_changed {
                    on_changed();
                }
                window.show_undo_toast(&gettext("Security removed"), token);
            }
            Some(Err(error)) => window.show_toast(&depot_edit::depot_error_text(error)),
            None => {
                dialog.close();
            }
        }
    });
    alert.present(Some(dialog));
}

// ---------------------------------------------------------------------------
// Update Prices
// ---------------------------------------------------------------------------

fn present_prices_dialog(window: &KontofuxWindow, account_id: u64) {
    let app = window.app();
    let settings = app.settings();
    let Some(rows) = app.with_database(|database| depot_edit::price_rows(database, account_id, settings)) else {
        return;
    };
    if rows.is_empty() {
        window.show_toast(&gettext("This securities account holds nothing to price."));
        return;
    }
    let today = kontofux_app::dates::today();
    let too_late = gettext("Prices can’t be entered for a day still to come.");
    let date = DateRow::new(&gettext("Date"), DateRules::new(&gettext("Date")).until(|today| today, &too_late), "");
    date.set_date(Some(today));
    let date_group = adw::PreferencesGroup::new();
    date.add_to(&date_group);
    let prices_group = plain_text::preferences_group(
        &gettext("Prices"),
        &gettext(
            "The value of each position is its quantity on that day times its price. A position left empty keeps its last price.",
        ),
    );
    let price_rows: Vec<adw::EntryRow> = rows
        .iter()
        .map(|row| {
            let entry = plain_text::entry_row(&row.name);
            entry.set_text(&row.text);
            entry.set_input_purpose(gtk::InputPurpose::Number);
            let unit = suffix_label();
            unit.set_label(&depot_edit::price_unit_text(row.unit));
            entry.add_suffix(&unit);
            prices_group.add(&entry);
            entry
        })
        .collect();
    let page = adw::PreferencesPage::new();
    page.set_vexpand(true);
    page.add(&date_group);
    page.add(&prices_group);
    let error = error_label();
    error.set_margin_bottom(12);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&page);
    content.append(&error);
    let (dialog, save) = form_dialog(&gettext("Update Prices"), &gettext("_Save"), &content);
    submit_on_enter(&date.row, &save);
    for row in &price_rows {
        submit_on_enter(row, &save);
    }

    let weak_dialog = dialog.downgrade();
    let weak_window = window.downgrade();
    save.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        error.set_visible(false);
        for row in &price_rows {
            mark_invalid(row, false);
        }
        let as_of = match date.read_required() {
            Ok(day) => day,
            Err(problem) => return show_error(&error, &problem),
        };
        let texts: Vec<String> = price_rows.iter().map(|row| row.text().to_string()).collect();
        let prices = match depot_edit::read_prices(&rows, &texts, settings.number_format()) {
            Ok(prices) => prices,
            Err(problem) => {
                show_error(&error, &problem.message);
                if let Some(row) = problem.row.and_then(|index| price_rows.get(index)) {
                    mark_invalid(row, true);
                    row.grab_focus();
                }
                return;
            }
        };
        match window.app().core().try_mutate(Change::Ledger, |db| db.record_manual_snapshot(account_id, as_of, &prices))
        {
            Some(Err(problem)) => show_error(&error, &depot_edit::depot_error_text(problem)),
            Some(Ok(())) | None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(window));
}

// ---------------------------------------------------------------------------
// Get Older Movements From Bank
// ---------------------------------------------------------------------------

/// Asks from which day on to fetch the depot's movements, then
/// synchronizes it from then on.
async fn fetch_older_movements(window: &KontofuxWindow, account_id: u64) {
    let today = kontofux_app::dates::today();
    let first_day = DateRow::new(&first_day_label(), first_day_rules(), "");
    first_day.set_date(Some(today.add_days(-HISTORY_PRESELECTION_DAYS)));
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Get Older Movements From Bank")),
        Some(&gettext(
            "Choose the first day to get purchases, sales and transfers for. Banks usually ask for a TAN to send movements older than 90 days, and many keep them for a limited time only.",
        )),
    );
    dialog.add_response("cancel", &gettext("_Cancel"));
    dialog.add_response("fetch", &gettext("_Get Movements"));
    dialog.set_response_appearance("fetch", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("fetch"));
    dialog.set_close_response("cancel");
    first_day.ask_in(&dialog, "fetch");
    if dialog.choose_future(window).await != "fetch" {
        return;
    }
    let Some(from) = first_day.date() else { return };
    crate::bank_sync::synchronize(window, SyncScope::Account(account_id), Some(from.min(today))).await;
}

/// The answer naming the securities account `name` when "Record as…"
/// asks which one: its name as typed (an underscore is no mnemonic), or a
/// generic one for a name left empty.
fn depot_response_label(name: &str) -> String {
    if name.trim().is_empty() {
        gettext("Securities Account")
    } else {
        plain_text::without_mnemonics(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry without a security asks for one instead of taking the first.
    #[test]
    fn no_security_is_chosen_for_the_user() {
        let securities = || -> Vec<SecurityChoice> {
            let choice = |id| SecurityChoice { id, label: format!("{id}"), quantity_kind: QuantityKind::Units };
            [7, 3, 9].map(choice).into()
        };
        let offered = |chosen| {
            let (offered, selected) = offered_securities(securities(), chosen);
            let ids: Vec<_> = offered.iter().map(|security| security.as_ref().map(|security| security.id)).collect();
            (ids, selected)
        };
        assert_eq!(offered(Some(3)), (vec![Some(7), Some(3), Some(9)], 1));
        // None was asked for, or it was removed meanwhile.
        for chosen in [None, Some(4)] {
            assert_eq!(offered(chosen), (vec![None, Some(7), Some(3), Some(9)], 0), "{chosen:?}");
        }
    }

    #[test]
    fn a_securities_account_s_name_answers_as_it_is_written() {
        for (name, label) in [("Broker", "Broker"), ("ETF_Sparplan", "ETF__Sparplan"), ("  ", "Securities Account")] {
            assert_eq!(depot_response_label(name), label, "{name:?}");
        }
    }
}
