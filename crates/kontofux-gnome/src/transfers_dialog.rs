/* transfers_dialog.rs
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

// "Transfers Between Your Accounts" (Reports menu, and the hint on the
// Reports tab when there are suggestions): what Kontofux can't decide
// alone about money moved between the user's own accounts.
//
// - Possible transfers: transactions with one payee named like an account
//   holder or described as a transfer (`Analysis::transfer_suggestions`).
//   "Yes" marks them as transfers (with an IBAN it offers to add the
//   account instead, which covers future ones too); "No" remembers the
//   payee isn't an own account. Activating a row shows its transactions.
//   After them, transactions that may pay for a securities purchase or
//   sale (`Analysis::depot_payment_suggestions`): "Yes" links one to the
//   entry it fits, or records it as a new entry; "No" remembers it pays
//   for nothing in that securities account.
// - Your other accounts: the user's accounts outside Kontofux (a depot, an
//   account at another bank), added, changed and removed here; money to or
//   from them moves between the user's accounts, saved if the account is
//   for savings.
//
// Every change can be undone from its toast. The dialog lists anew from
// every published analysis, so it never shows a stale suggestion.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_core::depot::{DepotPaymentSuggestion, PaymentLink};
use kontofux_core::reports::{OtherAccount, OtherAccountKind, TransferMark, TransferSuggestion};
use kontofux_core::{Settings, Transaction};

use crate::change::Change;
use crate::depot_payments::{self, SuggestionTexts};
use crate::iban_text::{self, IbanText, Piece};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::window::KontofuxWindow;

/// The open dialog's widgets.
pub(crate) struct Transfers {
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    suggestions: adw::PreferencesGroup,
    others: adw::PreferencesGroup,
    /// The rows shown in the two groups.
    rows: RefCell<Vec<(adw::PreferencesGroup, adw::ActionRow)>>,
}

/// Refreshes the window's open "Transfers Between Your Accounts" dialog,
/// if any, from the newest analysis.
pub(crate) fn analysis_changed(window: &KontofuxWindow) {
    let transfers = window.imp().transfers.borrow().upgrade();
    if let Some(transfers) = transfers {
        transfers.load();
    }
}

/// How an account outside Kontofux is described under its name, e.g.
/// "DE02120300000000202051 · Savings and investments" (the IBAN shown in
/// blocks).
pub(crate) fn other_account_subtitle(other: &OtherAccount) -> IbanText {
    let kind = match other.kind {
        OtherAccountKind::Savings => gettext("Savings and investments"),
        OtherAccountKind::Everyday => gettext("Everyday account"),
    };
    IbanText::join([Piece::Iban(other.iban.clone()), Piece::Text(kind)], " · ")
}

impl Transfers {
    /// Lists the suggestions of the newest analysis and the accounts
    /// outside Kontofux, instead of what the dialog showed.
    fn load(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.app();
        let settings = app.settings();
        let analysis = app.analysis();
        let suggestions: Vec<TransferSuggestion> =
            analysis.as_ref().map(|analysis| analysis.transfer_suggestions().to_vec()).unwrap_or_default();
        let (others, payments): (Vec<OtherAccount>, Vec<(DepotPaymentSuggestion, SuggestionTexts)>) = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            let suggested = analysis.iter().flat_map(|analysis| analysis.depot_payment_suggestions());
            let wanted: HashSet<u64> = suggested.clone().map(|suggestion| suggestion.transaction).collect();
            let found: HashMap<u64, &Transaction> =
                database.transactions_with_ids(&wanted).map(|transaction| (transaction.id, transaction)).collect();
            let payments = suggested
                .filter_map(|suggestion| {
                    let transaction = found.get(&suggestion.transaction)?;
                    Some((*suggestion, depot_payments::suggestion_texts(database, transaction, suggestion, settings)?))
                })
                .collect();
            (database.other_accounts().to_vec(), payments)
        };
        for (group, row) in self.rows.take() {
            group.remove(&row);
        }
        let mut rows = Vec::new();
        if suggestions.is_empty() && payments.is_empty() {
            rows.push((self.suggestions.clone(), placeholder(&gettext("No possible transfers right now."))));
        }
        for suggestion in suggestions {
            rows.push((self.suggestions.clone(), self.suggestion_row(suggestion, settings)));
        }
        for (suggestion, texts) in payments {
            rows.push((self.suggestions.clone(), self.payment_row(suggestion, texts)));
        }
        if others.is_empty() {
            rows.push((self.others.clone(), placeholder(&gettext("No accounts outside Kontofux yet."))));
        }
        for other in others {
            rows.push((self.others.clone(), self.other_row(other)));
        }
        for (group, row) in &rows {
            group.add(row);
        }
        self.rows.replace(rows);
    }

    fn suggestion_row(self: &Rc<Self>, suggestion: TransferSuggestion, settings: Settings) -> adw::ActionRow {
        let row = plain_text::action_row(&suggestion.name, "");
        iban_text::set_subtitle(&row, &crate::report_text::suggestion_subtitle(&suggestion, settings));
        row.set_subtitle_lines(0);
        row.set_activatable(true);
        row.set_tooltip_text(Some(&gettext("Show Transactions")));
        let suggestion = Rc::new(suggestion);
        let yes = gtk::Button::builder().label(gettext("_Yes")).use_underline(true).valign(gtk::Align::Center).build();
        let no = gtk::Button::builder().label(gettext("_No")).use_underline(true).valign(gtk::Align::Center).build();
        // Translators: the accessible names of the buttons answering
        // whether a payee's transactions moved money between the user's
        // accounts, {name} the payee.
        yes.update_property(&[gtk::accessible::Property::Label(
            &gettext("“{name}” Is My Account").replace("{name}", &suggestion.name),
        )]);
        no.update_property(&[gtk::accessible::Property::Label(
            &gettext("“{name}” Isn’t My Account").replace("{name}", &suggestion.name),
        )]);
        row.add_suffix(&yes);
        row.add_suffix(&no);
        // A decided row leaves the list until the next analysis lists the
        // suggestions anew.
        let (weak, confirmed, shown) = (Rc::downgrade(self), Rc::clone(&suggestion), row.downgrade());
        yes.connect_clicked(move |_| {
            if let (Some(transfers), Some(row)) = (weak.upgrade(), shown.upgrade()) {
                if transfers.confirm(&confirmed) {
                    row.set_visible(false);
                }
            }
        });
        let (weak, rejected, shown) = (Rc::downgrade(self), Rc::clone(&suggestion), row.downgrade());
        no.connect_clicked(move |_| {
            if let (Some(transfers), Some(row)) = (weak.upgrade(), shown.upgrade()) {
                if transfers.reject(&rejected) {
                    row.set_visible(false);
                }
            }
        });
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            if let Some(transfers) = weak.upgrade() {
                transfers.show_transactions(&suggestion);
            }
        });
        row
    }

    /// A transaction that may pay for a securities purchase or sale.
    fn payment_row(self: &Rc<Self>, suggestion: DepotPaymentSuggestion, texts: SuggestionTexts) -> adw::ActionRow {
        let row = plain_text::action_row(&texts.title, &texts.subtitle);
        row.set_subtitle_lines(0);
        row.set_activatable(true);
        row.set_tooltip_text(Some(&gettext("Show Transaction")));
        let yes = gtk::Button::builder().label(gettext("_Yes")).use_underline(true).valign(gtk::Align::Center).build();
        let no = gtk::Button::builder().label(gettext("_No")).use_underline(true).valign(gtk::Align::Center).build();
        yes.update_property(&[gtk::accessible::Property::Label(&texts.yes)]);
        no.update_property(&[gtk::accessible::Property::Label(&texts.no)]);
        row.add_suffix(&yes);
        row.add_suffix(&no);
        let (weak, shown) = (Rc::downgrade(self), row.downgrade());
        yes.connect_clicked(move |_| {
            if let (Some(transfers), Some(row)) = (weak.upgrade(), shown.upgrade()) {
                if transfers.confirm_payment(&suggestion) {
                    row.set_visible(false);
                }
            }
        });
        let (weak, shown) = (Rc::downgrade(self), row.downgrade());
        no.connect_clicked(move |_| {
            if let (Some(transfers), Some(row)) = (weak.upgrade(), shown.upgrade()) {
                if transfers.reject_payment(&suggestion) {
                    row.set_visible(false);
                }
            }
        });
        let (weak, title) = (Rc::downgrade(self), texts.title);
        row.connect_activated(move |_| {
            if let Some(transfers) = weak.upgrade() {
                let Some(window) = transfers.window.upgrade() else { return };
                transfers.dialog.close();
                window.show_transactions(&title, vec![suggestion.transaction]);
            }
        });
        row
    }

    /// "Yes" for a possible payment: linked to the entry it fits, or
    /// recorded as a new entry. Whether it is linked now.
    fn confirm_payment(self: &Rc<Self>, suggestion: &DepotPaymentSuggestion) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let Some(entry) = suggestion.entry else {
            crate::depot_dialogs::record_transaction_in(&window, suggestion.depot, suggestion.transaction);
            return false;
        };
        let payment = PaymentLink::Chosen(suggestion.transaction);
        match window.app().mutate_with_undo(Change::Ledger, |db| db.set_entry_payment(entry, payment)) {
            Some(Ok(((), token))) => {
                self.toasts.add_toast(window.undo_toast(&gettext("Payment linked"), token));
                true
            }
            Some(Err(error)) => {
                self.toasts.add_toast(plain_text::toast(&crate::depot_edit::depot_error_text(error)));
                false
            }
            None => false,
        }
    }

    /// "No" for a possible payment: it pays for nothing in that securities
    /// account. Whether that is recorded.
    fn reject_payment(self: &Rc<Self>, suggestion: &DepotPaymentSuggestion) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let (depot, transaction) = (suggestion.depot, suggestion.transaction);
        match window.app().mutate_with_undo(Change::Ledger, |db| db.reject_depot_payment(depot, transaction)) {
            Some(Ok(((), token))) => {
                let message = gettext("This transaction won’t be suggested again");
                self.toasts.add_toast(window.undo_toast(&message, token));
                true
            }
            Some(Err(error)) => {
                self.toasts.add_toast(plain_text::toast(&crate::depot_edit::depot_error_text(error)));
                false
            }
            None => false,
        }
    }

    fn other_row(self: &Rc<Self>, other: OtherAccount) -> adw::ActionRow {
        let row = plain_text::action_row(&other.name, "");
        iban_text::set_subtitle(&row, &other_account_subtitle(&other));
        row.set_activatable(true);
        row.set_tooltip_text(Some(&gettext("Edit Account")));
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(gettext("Remove Account"))
            .valign(gtk::Align::Center)
            .build();
        remove.add_css_class("flat");
        // Translators: the accessible name of a remove button, {name} an
        // account's name.
        remove.update_property(&[gtk::accessible::Property::Label(
            &gettext("Remove “{name}”").replace("{name}", &other.name),
        )]);
        row.add_suffix(&remove);
        let (id, name) = (other.id, other.name.clone());
        let weak = Rc::downgrade(self);
        remove.connect_clicked(move |_| {
            if let Some(transfers) = weak.upgrade() {
                transfers.remove(id, &name);
            }
        });
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            if let Some(transfers) = weak.upgrade() {
                transfers.edit(Some(&other), None);
            }
        });
        row
    }

    /// "Yes": with an IBAN, add the account (covers future ones too), else
    /// mark the transactions as transfers. Whether they are marked now.
    fn confirm(self: &Rc<Self>, suggestion: &TransferSuggestion) -> bool {
        if let Some(iban) = &suggestion.iban {
            self.edit(None, Some((suggestion.name.clone(), iban.clone())));
            return false;
        }
        let Some(window) = self.window.upgrade() else { return false };
        let ids: HashSet<u64> = suggestion.transactions.iter().copied().collect();
        let change = {
            let app = window.app();
            let session = app.session();
            let Some(session) = session.as_ref() else { return false };
            Change::of_transfer_marks(crate::transaction_rows::RowNames::has_depots(&session.database))
        };
        let result = window.app().mutate_with_undo(change.on(ids.iter().copied()), |db| {
            Ok::<_, std::convert::Infallible>(db.set_transfer_marks(&ids, Some(TransferMark::Transfer)))
        });
        if let Some(Ok((changed, token))) = result {
            let message = ngettext(
                "{n} transaction marked as a transfer between your accounts",
                "{n} transactions marked as transfers between your accounts",
                u32::try_from(changed).unwrap_or(u32::MAX),
            )
            .replace("{n}", &changed.to_string());
            self.toasts.add_toast(window.undo_toast(&message, token));
            return true;
        }
        false
    }

    /// "No": the payee isn't one of the user's accounts. Whether that is
    /// recorded.
    fn reject(self: &Rc<Self>, suggestion: &TransferSuggestion) -> bool {
        let Some(window) = self.window.upgrade() else { return false };
        let key = suggestion.key.clone();
        match window.app().mutate_with_undo(Change::Categorisation, |db| db.set_transfer_rejected(key, true)) {
            Some(Ok((_, token))) => {
                // Translators: {name} a payee.
                let message = gettext("“{name}” won’t be suggested again").replace("{name}", &suggestion.name);
                self.toasts.add_toast(window.undo_toast(&message, token));
                true
            }
            Some(Err(error)) => {
                self.toasts.add_toast(plain_text::toast(&crate::reports::report_error_message(error)));
                false
            }
            None => false,
        }
    }

    fn remove(self: &Rc<Self>, id: u64, name: &str) {
        let Some(window) = self.window.upgrade() else { return };
        // Not found (removed meanwhile): nothing changed, nothing to undo.
        let result = window
            .app()
            .mutate_with_undo(Change::Categorisation, |db| db.remove_other_account(id).then_some(()).ok_or(()));
        if let Some(Ok(((), token))) = result {
            // Translators: {name} an account outside Kontofux.
            let message = gettext("“{name}” removed").replace("{name}", name);
            self.toasts.add_toast(window.undo_toast(&message, token));
            self.load();
        }
    }

    fn edit(self: &Rc<Self>, editing: Option<&OtherAccount>, prefill: Option<(String, String)>) {
        let Some(window) = self.window.upgrade() else { return };
        let weak = Rc::downgrade(self);
        present_other_account(&window, &self.dialog, editing, prefill, move || {
            if let Some(transfers) = weak.upgrade() {
                transfers.load();
            }
        });
    }

    /// Closes the dialog and shows the suggestion's transactions on the
    /// Transactions tab.
    fn show_transactions(&self, suggestion: &TransferSuggestion) {
        let Some(window) = self.window.upgrade() else { return };
        self.dialog.close();
        window.show_transactions(&suggestion.name, suggestion.transactions.to_vec());
    }
}

/// A dim row saying that a group is empty.
fn placeholder(text: &str) -> adw::ActionRow {
    let row = plain_text::action_row(text, "");
    row.add_css_class("dim-label");
    row
}

/// Opens "Transfers Between Your Accounts" on `window`.
pub(crate) fn present(window: &KontofuxWindow) {
    let suggestions = plain_text::preferences_group(
        &gettext("Possible Transfers"),
        &gettext(
            "Did these move money between your own accounts? Kontofux found them named like an account holder or described as transfers.",
        ),
    );
    let others = plain_text::preferences_group(
        &gettext("Your Other Accounts"),
        &gettext(
            "Your accounts that aren’t in Kontofux, such as a depot or an account at another bank. Money moved to or from them isn’t income or spending.",
        ),
    );
    let add = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text(gettext("Add Account"))
        .valign(gtk::Align::Center)
        .build();
    add.add_css_class("flat");
    add.update_property(&[gtk::accessible::Property::Label(&gettext("Add Account"))]);
    others.set_header_suffix(Some(&add));
    let page = adw::PreferencesPage::new();
    page.add(&suggestions);
    page.add(&others);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&toasts));
    let dialog = adw::Dialog::builder()
        .title(gettext("Transfers Between Your Accounts"))
        .content_width(560)
        .content_height(640)
        .child(&toolbar)
        .build();

    let transfers = Rc::new(Transfers {
        window: window.downgrade(),
        dialog: dialog.clone(),
        toasts,
        suggestions,
        others,
        rows: RefCell::default(),
    });
    let weak = Rc::downgrade(&transfers);
    add.connect_clicked(move |_| {
        if let Some(transfers) = weak.upgrade() {
            transfers.edit(None, None);
        }
    });
    transfers.load();
    window.imp().transfers.replace(Rc::downgrade(&transfers));
    let keep = RefCell::new(Some(transfers));
    dialog.connect_closed(move |_| {
        keep.take();
    });
    dialog.present(Some(window));
}

/// Asks for an account outside Kontofux, over `parent`: a new one
/// (`prefill`: name and IBAN to start with) or `editing`. `on_saved` runs
/// after it was saved.
pub(crate) fn present_other_account(
    window: &KontofuxWindow,
    parent: &impl IsA<gtk::Widget>,
    editing: Option<&OtherAccount>,
    prefill: Option<(String, String)>,
    on_saved: impl Fn() + 'static,
) {
    let name_row = plain_text::entry_row(&gettext("Name"));
    let iban_row = plain_text::entry_row(&gettext("IBAN"));
    iban_text::connect_entry(&iban_row, |_| true);
    let savings_row = plain_text::switch_row(&gettext("Savings or Investments"));
    savings_row.set_subtitle(&gettext("Money moved there counts as saved."));
    let (name, iban, savings) = match (editing, &prefill) {
        (Some(other), _) => (other.name.clone(), other.iban.clone(), other.kind == OtherAccountKind::Savings),
        (None, Some((name, iban))) => (name.clone(), iban.clone(), false),
        (None, None) => (String::new(), String::new(), false),
    };
    name_row.set_text(&name);
    iban_row.set_text(&iban);
    savings_row.set_active(savings);
    let group = adw::PreferencesGroup::new();
    group.set_plain_description(&gettext(
        "Money to or from this IBAN then moves between your accounts, also in future transactions.",
    ));
    group.add(&name_row);
    group.add(&iban_row);
    group.add(&savings_row);
    let page = adw::PreferencesPage::new();
    page.add(&group);

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(&if editing.is_some() { gettext("_Save") } else { gettext("_Add") });
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toasts));
    let title = if editing.is_some() { gettext("Edit Account") } else { gettext("Add Your Other Account") };
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(400).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    for row in [&name_row, &iban_row] {
        row.connect_changed(|row| row.remove_css_class("error"));
    }
    let editing = editing.map(|other| other.id);
    let (weak_dialog, weak_window) = (dialog.downgrade(), window.downgrade());
    let focus = name_row.clone();
    save.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        let kind = if savings_row.is_active() { OtherAccountKind::Savings } else { OtherAccountKind::Everyday };
        let (name, iban) = (name_row.text(), iban_row.text());
        let result = window.app().try_mutate(Change::Categorisation, |db| match editing {
            Some(id) => db.update_other_account(id, &name, &iban, kind).map(|()| id),
            None => db.add_other_account(&name, &iban, kind),
        });
        match result {
            Some(Ok(_)) => {
                dialog.close();
                window.show_toast(&gettext("Account saved"));
                on_saved();
            }
            Some(Err(error)) => {
                let row: &adw::EntryRow = match error {
                    kontofux_core::reports::ReportDataError::InvalidIban
                    | kontofux_core::reports::ReportDataError::IbanTaken => &iban_row,
                    _ => &name_row,
                };
                row.add_css_class("error");
                toasts.add_toast(plain_text::toast(&crate::reports::report_error_message(error)));
            }
            None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(parent));
    focus.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_outside_kontofux_shows_its_iban_and_kind() {
        let other = OtherAccount {
            id: 1,
            name: "Depot".to_string(),
            iban: "DE02120300000000202051".to_string(),
            kind: OtherAccountKind::Savings,
        };
        let subtitle = other_account_subtitle(&other);
        assert_eq!(subtitle.text, "DE02120300000000202051 · Savings and investments");
        assert_eq!(subtitle.iban, Some(0..22));
        let everyday = OtherAccount { kind: OtherAccountKind::Everyday, ..other };
        assert!(other_account_subtitle(&everyday).text.ends_with(" · Everyday account"));
    }
}
