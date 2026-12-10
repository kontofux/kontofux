/* account_dialog.rs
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

// A single dialog that serves two purposes: "New Account" (name/balance/
// type/group plus every bank detail worth typing in by hand, including a
// legacy account number/bank code for accounts that only ever had one of
// those, no IBAN) and "Edit Account" (all of the above, plus the two fields
// normally only ever populated by an import or bank sync — available
// balance and balance date — which a fresh manually-created account has no
// meaningful value for yet, so those two rows stay hidden until editing an
// account that might actually have them).
//
// Self-contained — it only needs the list of existing group names to
// populate its Group dropdown, and reports the finished result via a plain
// callback rather than a full GObject signal, since nothing outside this
// dialog needs to observe it.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_core::{sepa, Account, Date, Money, NumberFormat};

use crate::amount_entry::{amount_error_message, connect_amount_with_currency_row, parse_amount_text, parse_currency};
use crate::dates;
use crate::i18n::gettext_noop;
use crate::payment_form::iban_problem;

/// The account types offered in the dialog's Type dropdown, paired with
/// their (untranslated) display labels; translated at the point of use,
/// see `setup`.
const ACCOUNT_TYPES: &[(kontofux_core::AccountType, &str)] = &[
    (kontofux_core::AccountType::Checking, gettext_noop("Checking")),
    (kontofux_core::AccountType::Savings, gettext_noop("Savings")),
    (kontofux_core::AccountType::CreditCard, gettext_noop("Credit Card")),
    (kontofux_core::AccountType::Cash, gettext_noop("Cash")),
    (kontofux_core::AccountType::Loan, gettext_noop("Loan")),
    (kontofux_core::AccountType::Investment, gettext_noop("Investment")),
    (kontofux_core::AccountType::Depot, gettext_noop("Securities Account")),
];

/// The user's input from a completed dialog, whether creating or editing.
pub(crate) struct AccountDraft {
    pub name: String,
    pub account_type: kontofux_core::AccountType,
    pub group: String,
    /// In the account's (possibly just changed) currency, like
    /// `available_balance`.
    pub balance: Money,
    pub available_balance: Option<Money>,
    pub owner: Option<String>,
    pub iban: Option<String>,
    pub bic: Option<String>,
    pub account_number: Option<String>,
    pub bank_code: Option<String>,
    pub comment: Option<String>,
    pub balance_date: Option<Date>,
}

/// Callback run once the user successfully submits the dialog.
type OnSubmit = Box<dyn Fn(AccountDraft)>;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/account-dialog.ui")]
    pub struct KontofuxAccountDialog {
        #[template_child]
        pub name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub balance_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub available_balance_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub balance_date_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub type_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub group_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub new_group_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub owner_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub comment_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub currency_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub iban_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub bic_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub account_number_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub bank_code_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub submit_button: TemplateChild<gtk::Button>,

        /// Group names shown in `group_row`, in the same order as its
        /// model, so a selected index can be turned back into a name.
        pub(crate) existing_groups: RefCell<Vec<String>>,

        /// How the balances are shown and read.
        pub(crate) number_format: Cell<NumberFormat>,

        /// The edited account's stored IBAN, as shown in `iban_row`.
        pub(crate) original_iban: RefCell<Option<String>>,

        pub(crate) on_submit: RefCell<Option<OnSubmit>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxAccountDialog {
        const NAME: &'static str = "KontofuxAccountDialog";
        type Type = super::KontofuxAccountDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for KontofuxAccountDialog {}
    impl WidgetImpl for KontofuxAccountDialog {}
    impl AdwDialogImpl for KontofuxAccountDialog {}
}

glib::wrapper! {
    pub struct KontofuxAccountDialog(ObjectSubclass<imp::KontofuxAccountDialog>)
        @extends gtk::Widget, adw::Dialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl KontofuxAccountDialog {
    /// A blank "New Account" dialog offering `existing_groups` (in this
    /// order) plus a "New Group…" option in the Group dropdown.
    /// Balances are shown and read in `format`.
    pub(crate) fn new_for_create(existing_groups: &[String], format: NumberFormat) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(existing_groups, None, format);
        dialog
    }

    /// An "Edit Account" dialog pre-filled from `account`'s current values
    /// (a member of the group named `current_group_name`), exposing every
    /// field on it (unlike the create dialog, which only shows the subset
    /// worth typing in by hand for a brand new account).
    pub(crate) fn new_for_edit(
        account: &Account,
        current_group_name: &str,
        existing_groups: &[String],
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(existing_groups, Some((account, current_group_name)), format);
        dialog
    }

    /// Registers `f` to run once the user successfully submits the form.
    /// The dialog closes itself right after.
    pub(crate) fn connect_submit(&self, f: impl Fn(AccountDraft) + 'static) {
        self.imp().on_submit.replace(Some(Box::new(f)));
    }

    fn setup(&self, existing_groups: &[String], editing: Option<(&Account, &str)>, format: NumberFormat) {
        let imp = self.imp();
        imp.number_format.set(format);
        imp.existing_groups.replace(existing_groups.to_vec());

        let type_labels: Vec<String> = ACCOUNT_TYPES.iter().map(|(_, label)| gettext(*label)).collect();
        let type_items: Vec<&str> = type_labels.iter().map(String::as_str).collect();
        imp.type_row.set_model(Some(&gtk::StringList::new(&type_items)));

        let new_group_index = existing_groups.len() as u32;
        let mut group_labels: Vec<String> = existing_groups.to_vec();
        group_labels.push(gettext("New Group…"));
        let group_items: Vec<&str> = group_labels.iter().map(String::as_str).collect();
        imp.group_row.set_model(Some(&gtk::StringList::new(&group_items)));

        // Unlike the two below, `account_number`/`bank_code` stay visible
        // when creating an account too: plenty of accounts are only ever
        // identified by a legacy account number/bank code rather than an
        // IBAN/BIC (or in addition to one), so they're not import/sync-only
        // fields the way `available_balance`/`balance_date` are.
        for row in [&imp.available_balance_row, &imp.balance_date_row] {
            row.set_visible(editing.is_some());
        }

        match editing {
            Some((account, _current_group_name)) => {
                self.set_title(&gettext("Edit Account"));
                imp.submit_button.set_label(&gettext("Save"));

                imp.name_row.set_text(&account.name);
                imp.balance_row.set_text(&format.format_amount(account.balance));
                if let Some(available) = account.available_balance {
                    imp.available_balance_row.set_text(&format.format_amount(available));
                }
                if let Some(date) = account.balance_date {
                    imp.balance_date_row.set_text(&dates::format_date(date));
                }
                imp.owner_row.set_text(account.owner.as_deref().unwrap_or_default());
                imp.comment_row.set_text(account.comment.as_deref().unwrap_or_default());
                imp.currency_row.set_text(account.currency().as_str());
                imp.iban_row.set_text(account.iban.as_deref().unwrap_or_default());
                imp.original_iban.replace(optional_text(&imp.iban_row));
                imp.bic_row.set_text(account.bic.as_deref().unwrap_or_default());
                imp.account_number_row.set_text(account.account_number.as_deref().unwrap_or_default());
                imp.bank_code_row.set_text(account.bank_code.as_deref().unwrap_or_default());

                let type_index = ACCOUNT_TYPES.iter().position(|(t, _)| *t == account.account_type).unwrap_or(0);
                imp.type_row.set_selected(type_index as u32);
            }
            None => {
                imp.type_row.set_selected(0);
            }
        }

        let current_group_index = editing
            .and_then(|(_, current_group_name)| existing_groups.iter().position(|group| group == current_group_name))
            .unwrap_or(0);
        imp.group_row.set_selected(current_group_index as u32);
        imp.new_group_row.set_visible(imp.group_row.selected() == new_group_index);

        let new_group_row = imp.new_group_row.clone();
        imp.group_row.connect_selected_notify(move |row| {
            new_group_row.set_visible(row.selected() == new_group_index);
        });

        // Enter submits the form regardless of which field has focus: each
        // entry row's own "activate" (Enter) is wired to submit, and the
        // submit button is set as the dialog's default widget as a
        // fallback for when e.g. a dropdown has focus instead.
        self.set_default_widget(Some(&*imp.submit_button));

        let dialog = self.downgrade();
        imp.cancel_button.connect_clicked(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
        });

        let dialog = self.downgrade();
        imp.submit_button.connect_clicked(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.try_submit();
            }
        });

        // AdwEntryRow doesn't fire GtkText's usual "activate" signal for
        // Enter; it fires its own "entry-activated" instead (the plain
        // `connect_activate` a row gets via GtkListBoxRow is for row
        // selection/double-click, unrelated to typing Enter into the row).
        for entry in [
            &imp.name_row,
            &imp.balance_row,
            &imp.available_balance_row,
            &imp.balance_date_row,
            &imp.new_group_row,
            &imp.owner_row,
            &imp.comment_row,
            &imp.currency_row,
            &imp.iban_row,
            &imp.bic_row,
            &imp.account_number_row,
            &imp.bank_code_row,
        ] {
            let dialog = self.downgrade();
            entry.connect_entry_activated(move |_| {
                if let Some(d) = dialog.upgrade() {
                    d.try_submit();
                }
            });
        }

        // Show balances in the configured format once the user is done
        // with them, and again for a newly entered currency.
        for balance_row in [&*imp.balance_row, &*imp.available_balance_row] {
            connect_amount_with_currency_row(balance_row, &imp.currency_row, format);
        }
    }

    fn show_error(&self, message: &str) {
        let imp = self.imp();
        imp.error_label.set_label(message);
        imp.error_label.set_visible(true);
    }

    fn try_submit(&self) {
        let imp = self.imp();
        imp.error_label.set_visible(false);

        let name = imp.name_row.text().trim().to_string();
        if name.is_empty() {
            self.show_error(&gettext("Please enter a name."));
            imp.name_row.grab_focus();
            return;
        }

        // The currency decides how many decimal places the amounts may
        // have, so it is validated first.
        let Some(currency) = parse_currency(&imp.currency_row.text()) else {
            self.show_error(&gettext("Currency must be a 3-letter code, e.g. EUR."));
            imp.currency_row.grab_focus();
            return;
        };

        let format = imp.number_format.get();
        let balance = match parse_amount_text(format, &imp.balance_row.text(), currency) {
            Ok(balance) => balance,
            Err(error) => {
                let not_a_number = gettext("Balance must be a number, for example {example}.");
                self.show_error(&amount_error_message(error, &not_a_number, format, currency));
                imp.balance_row.grab_focus();
                return;
            }
        };

        let available_balance_text = imp.available_balance_row.text();
        let available_balance = if available_balance_text.trim().is_empty() {
            None
        } else {
            match parse_amount_text(format, &available_balance_text, currency) {
                Ok(value) => Some(value),
                Err(error) => {
                    let not_a_number = gettext("Available balance must be a number, for example {example}.");
                    self.show_error(&amount_error_message(error, &not_a_number, format, currency));
                    imp.available_balance_row.grab_focus();
                    return;
                }
            }
        };

        let balance_date_text = imp.balance_date_row.text();
        let balance_date = if balance_date_text.trim().is_empty() {
            None
        } else {
            // A balance can't be known for a day still to come; a future
            // date would also make every later sync or import look older.
            let today = dates::today();
            match dates::parse_entry(&balance_date_text, today) {
                Ok(date) => Some(date),
                Err(error) => {
                    let too_late = gettext("The balance date can't be in the future.");
                    self.show_error(&dates::entry_error_message(error, &gettext("Balance date"), &too_late, today));
                    imp.balance_date_row.grab_focus();
                    return;
                }
            }
        };

        // Imports find the account by its IBAN: a typo would make them
        // report "No account matches". An IBAN left as it was stored (from
        // the bank, a statement or the demo data) is kept as it is, so
        // editing anything else never fails over it.
        let typed = optional_text(&imp.iban_row);
        let unchanged = typed.is_some() && typed == *imp.original_iban.borrow();
        let checked = if unchanged { Ok(typed) } else { typed.map(|text| sepa::validate_any_iban(&text)).transpose() };
        let iban = match checked {
            Ok(iban) => iban,
            Err(error) => {
                self.show_error(&iban_problem(error));
                imp.iban_row.grab_focus();
                return;
            }
        };

        let account_type = ACCOUNT_TYPES
            .get(imp.type_row.selected() as usize)
            .map(|(account_type, _)| *account_type)
            .unwrap_or(kontofux_core::AccountType::Checking);

        let selected = imp.group_row.selected() as usize;
        let group = if selected < imp.existing_groups.borrow().len() {
            imp.existing_groups.borrow()[selected].clone()
        } else {
            let new_group = imp.new_group_row.text().trim().to_string();
            if new_group.is_empty() {
                self.show_error(&gettext("Please enter a group name."));
                imp.new_group_row.grab_focus();
                return;
            }
            new_group
        };

        let draft = AccountDraft {
            name,
            account_type,
            group,
            balance,
            available_balance,
            owner: optional_text(&imp.owner_row),
            iban,
            bic: optional_text(&imp.bic_row),
            account_number: optional_text(&imp.account_number_row),
            bank_code: optional_text(&imp.bank_code_row),
            comment: optional_text(&imp.comment_row),
            balance_date,
        };

        if let Some(callback) = imp.on_submit.borrow_mut().take() {
            callback(draft);
        }
        self.close();
    }
}

/// `row`'s text, trimmed, or `None` if that leaves nothing — the shape
/// every free-text `Option<String>` account field on the draft needs.
fn optional_text(row: &adw::EntryRow) -> Option<String> {
    let text = row.text().trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::ACCOUNT_TYPES;
    use kontofux_core::AccountType;

    #[test]
    fn every_account_type_is_offered_once() {
        let all = [
            AccountType::Checking,
            AccountType::Savings,
            AccountType::CreditCard,
            AccountType::Cash,
            AccountType::Loan,
            AccountType::Investment,
            AccountType::Depot,
        ];
        for account_type in all {
            // Exhaustive: a new type doesn't compile until it is listed here.
            match account_type {
                AccountType::Checking
                | AccountType::Savings
                | AccountType::CreditCard
                | AccountType::Cash
                | AccountType::Loan
                | AccountType::Investment
                | AccountType::Depot => {}
            }
            assert_eq!(ACCOUNT_TYPES.iter().filter(|(offered, _)| *offered == account_type).count(), 1);
        }
        assert_eq!(ACCOUNT_TYPES.len(), all.len());
    }
}
