/* transaction_dialog.rs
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

// A single dialog that serves two purposes: "New Transaction" (for manual
// entry — the kind of transaction an offline/cash account never gets from
// an import) and "Edit Transaction" (the same fields, pre-filled from an
// existing one). Deliberately doesn't expose every field
// `kontofux_core::Transaction` has — the SEPA/import-only technical fields
// (IBAN, BIC, mandate reference, end-to-end reference, ...) have no
// meaningful value for a hand-entered transaction and stay untouched by
// this dialog either way, same as `KontofuxAccountDialog` leaves plenty of
// `Account` fields alone for a fresh manual account.
//
// Self-contained — it only needs the accounts and categories to populate
// its dropdowns, and reports the finished result via a plain callback
// rather than a full GObject signal, since nothing outside this dialog
// needs to observe it.
// (`AccountChoice` and `TransactionDraft` are `kontofux_app::
// transaction_dialog`.)

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_core::{Category, Currency, NumberFormat, Transaction};

use crate::amount_entry::{connect_amount_formatting, reformat_amount};
use crate::date_row::DateRow;
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text};
use kontofux_app::date_row::DateRules;
use kontofux_app::dates;
use kontofux_app::transaction_dialog::{AccountChoice, TransactionDraft};

/// Callback run once the user successfully submits the dialog.
type OnSubmit = Box<dyn Fn(TransactionDraft)>;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/transaction-dialog.ui")]
    pub struct KontofuxTransactionDialog {
        #[template_child]
        pub account_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub counterparty_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub purpose_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub amount_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub currency_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub date_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub value_date_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub category_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub comment_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub booked_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub reviewed_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub submit_button: TemplateChild<gtk::Button>,

        /// Every account offered in `account_row`, in the same order as
        /// its model, so a selected index can be turned back into an id.
        pub(crate) accounts: RefCell<Vec<AccountChoice>>,
        /// The edited transaction's account and amount currency.
        pub(crate) original: Cell<Option<(u64, Currency)>>,
        /// The currency of the amount, following the selected account.
        pub(crate) currency: Cell<Option<Currency>>,
        /// Categories offered in `category_row`, in the same order as its
        /// model *after* the leading "None" entry — so a selected index
        /// of `0` means no category, and `n` means `categories[n - 1]`.
        pub(crate) categories: RefCell<Vec<Category>>,

        /// `date_row` and `value_date_row` as rows for a date.
        pub(crate) booking_date: OnceCell<Rc<DateRow>>,
        pub(crate) value_date: OnceCell<Rc<DateRow>>,

        /// How the amount is shown and read.
        pub(crate) number_format: Cell<NumberFormat>,

        pub(crate) on_submit: RefCell<Option<OnSubmit>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxTransactionDialog {
        const NAME: &'static str = "KontofuxTransactionDialog";
        type Type = super::KontofuxTransactionDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl KontofuxTransactionDialog {
        pub(crate) fn booking_date(&self) -> &DateRow {
            self.booking_date.get_or_init(|| date_row(&self.date_row, &gettext("Booking date")))
        }

        pub(crate) fn value_date(&self) -> &DateRow {
            self.value_date.get_or_init(|| date_row(&self.value_date_row, &gettext("Value date")))
        }
    }

    fn date_row(row: &adw::EntryRow, name: &str) -> Rc<DateRow> {
        let too_late = gettext("The date may be at most 10 years ahead.");
        DateRow::around(row, DateRules::new(name).until(dates::latest_booking_date, &too_late), "")
    }

    impl ObjectImpl for KontofuxTransactionDialog {}
    impl WidgetImpl for KontofuxTransactionDialog {}
    impl AdwDialogImpl for KontofuxTransactionDialog {}
}

/// The first entry of the category choice: leave it to the rules, naming
/// the category they give if known, e.g. "Automatic (Groceries)".
pub(crate) fn automatic_label(automatic: Option<&str>) -> String {
    match automatic {
        // Translators: {category} is the category the rules give, e.g.
        // "Groceries".
        Some(category) => gettext("Automatic ({category})").replace("{category}", category),
        None => gettext("Automatic"),
    }
}

glib::wrapper! {
    pub struct KontofuxTransactionDialog(ObjectSubclass<imp::KontofuxTransactionDialog>)
        @extends gtk::Widget, adw::Dialog,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

impl KontofuxTransactionDialog {
    /// A blank "New Transaction" dialog for `accounts` (in the order to
    /// offer them), pre-selecting `preselected_account_id` if given and
    /// present — the account the sidebar was already scoped to when the
    /// user clicked "+", if it was scoped to exactly one. The booking date
    /// starts as today.
    pub(crate) fn new_for_create(
        accounts: &[AccountChoice],
        preselected_account_id: Option<u64>,
        categories: &[Category],
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(accounts, categories, None, None, format);
        let imp = dialog.imp();
        if let Some(index) = preselected_account_id.and_then(|id| accounts.iter().position(|a| a.id == id)) {
            imp.account_row.set_selected(index as u32);
        }
        imp.booking_date().set_date(Some(dates::today()));
        dialog.follow_account();
        dialog
    }

    /// An "Edit Transaction" dialog pre-filled from `transaction`'s
    /// current values; `automatic` names the category the rules give it.
    pub(crate) fn new_for_edit(
        transaction: &Transaction,
        accounts: &[AccountChoice],
        categories: &[Category],
        automatic: Option<&str>,
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(accounts, categories, Some(transaction), automatic, format);
        dialog
    }

    /// Registers `f` to run once the user successfully submits the form.
    /// The dialog closes itself right after.
    pub(crate) fn connect_submit(&self, f: impl Fn(TransactionDraft) + 'static) {
        self.imp().on_submit.replace(Some(Box::new(f)));
    }

    fn setup(
        &self,
        accounts: &[AccountChoice],
        categories: &[Category],
        editing: Option<&Transaction>,
        automatic: Option<&str>,
        format: NumberFormat,
    ) {
        let imp = self.imp();
        imp.accounts.replace(accounts.to_vec());
        // In tree order, children named with their parent.
        let names = kontofux_app::categories::full_names(categories);
        let ordered: Vec<Category> = kontofux_app::categories::tree_order(categories).into_iter().cloned().collect();
        imp.categories.replace(ordered.clone());
        let categories = ordered.as_slice();
        imp.number_format.set(format);
        imp.booking_date();
        imp.value_date();

        let account_labels: Vec<&str> = accounts.iter().map(|a| a.label.as_str()).collect();
        imp.account_row.set_model(Some(&gtk::StringList::new(&account_labels)));

        let mut category_labels: Vec<String> = vec![automatic_label(automatic)];
        category_labels.extend(categories.iter().map(|c| names.get(&c.id).cloned().unwrap_or_default()));
        let category_items: Vec<&str> = category_labels.iter().map(String::as_str).collect();
        imp.category_row.set_model(Some(&gtk::StringList::new(&category_items)));

        match editing {
            Some(transaction) => {
                self.set_title(&gettext("Edit Transaction"));
                imp.submit_button.set_label(&gettext("Save"));

                imp.original.set(Some((transaction.account_id, transaction.amount.currency())));
                if let Some(index) = accounts.iter().position(|a| a.id == transaction.account_id) {
                    imp.account_row.set_selected(index as u32);
                }
                imp.counterparty_row.set_text(&transaction.counterparty);
                imp.purpose_row.set_text(&transaction.purpose);
                imp.amount_row.set_text(&format.format_amount(transaction.amount));
                imp.booking_date().set_date(Some(transaction.booking_date));
                imp.value_date().set_date(transaction.value_date);
                let category_index = transaction
                    .category_id
                    .and_then(|id| categories.iter().position(|c| c.id == id))
                    .map(|index| index as u32 + 1)
                    .unwrap_or(0);
                imp.category_row.set_selected(category_index);
                imp.comment_row.set_text(transaction.comment.as_deref().unwrap_or_default());
                imp.booked_row.set_active(transaction.status.is_booked());
                imp.reviewed_row.set_active(transaction.checkmark);
            }
            None => {
                if !accounts.is_empty() {
                    imp.account_row.set_selected(0);
                }
            }
        }
        self.follow_account();
        let dialog = self.downgrade();
        imp.account_row.connect_selected_notify(move |_| {
            if let Some(d) = dialog.upgrade() {
                d.follow_account();
            }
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

        for entry in [
            &imp.counterparty_row,
            &imp.purpose_row,
            &imp.amount_row,
            &imp.date_row,
            &imp.value_date_row,
            &imp.comment_row,
        ] {
            let dialog = self.downgrade();
            entry.connect_entry_activated(move |_| {
                if let Some(d) = dialog.upgrade() {
                    d.try_submit();
                }
            });
        }

        // Show the amount in the configured format once the user is done
        // with it.
        let dialog = self.downgrade();
        connect_amount_formatting(&imp.amount_row, format, move || {
            dialog.upgrade().and_then(|d| d.imp().currency.get())
        });
    }

    /// Makes the amount's currency that of the selected account (see
    /// [`amount_currency`]) and shows the amount again for it.
    fn follow_account(&self) {
        let imp = self.imp();
        let selected = imp.accounts.borrow().get(imp.account_row.selected() as usize).map(|a| (a.id, a.currency));
        let currency = selected.map(|account| amount_currency(account, imp.original.get()));
        if currency == imp.currency.get() {
            return;
        }
        imp.currency.set(currency);
        imp.currency_label.set_label(currency.as_ref().map(Currency::as_str).unwrap_or_default());
        if let Some(currency) = currency {
            reformat_amount(&imp.amount_row, imp.number_format.get(), currency);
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

        let accounts = imp.accounts.borrow();
        if accounts.is_empty() {
            self.show_error(&gettext("Create an account before adding transactions."));
            return;
        }
        let Some(account) = accounts.get(imp.account_row.selected() as usize) else {
            self.show_error(&gettext("Please select an account."));
            return;
        };
        let account_id = account.id;
        let currency = amount_currency((account.id, account.currency), imp.original.get());
        drop(accounts);

        let booking_date = match imp.booking_date().read_required() {
            Ok(date) => date,
            Err(problem) => {
                self.show_error(&problem);
                return;
            }
        };
        let value_date = match imp.value_date().read() {
            Ok(date) => date,
            Err(problem) => {
                self.show_error(&problem);
                return;
            }
        };

        let format = imp.number_format.get();
        let amount = match parse_amount_text(format, &imp.amount_row.text(), currency) {
            Ok(amount) => amount,
            Err(error) => {
                let not_a_number = gettext("Amount must be a number, for example {example}.");
                self.show_error(&amount_error_message(error, &not_a_number, format, currency));
                imp.amount_row.grab_focus();
                return;
            }
        };

        let categories = imp.categories.borrow();
        let selected_category = imp.category_row.selected() as usize;
        let category_id =
            if selected_category == 0 { None } else { categories.get(selected_category - 1).map(|c| c.id) };
        drop(categories);

        let draft = TransactionDraft {
            account_id,
            booking_date,
            value_date,
            counterparty: imp.counterparty_row.text().trim().to_string(),
            purpose: imp.purpose_row.text().trim().to_string(),
            amount,
            category_id,
            comment: optional_text(&imp.comment_row),
            booked: imp.booked_row.is_active(),
            checkmark: imp.reviewed_row.is_active(),
        };

        if let Some(callback) = imp.on_submit.borrow_mut().take() {
            callback(draft);
        }
        self.close();
    }
}

/// `row`'s text, trimmed, or `None` if that leaves nothing.
fn optional_text(row: &adw::EntryRow) -> Option<String> {
    let text = row.text().trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// The currency of a transaction's amount on `account` (id, currency): the
/// account's own, so a manual entry always moves the balance — except when
/// editing a transaction that stays on its account, which keeps its own
/// currency (`original`: its account and currency), e.g. a foreign-currency
/// booking from the bank.
fn amount_currency(account: (u64, Currency), original: Option<(u64, Currency)>) -> Currency {
    match original {
        Some((original_account, original_currency)) if original_account == account.0 => original_currency,
        _ => account.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_automatic_entry_names_what_the_rules_give() {
        assert_eq!(automatic_label(Some("Groceries")), "Automatic (Groceries)");
        assert_eq!(automatic_label(None), "Automatic");
    }

    #[test]
    fn the_amount_follows_the_account_currency_unless_an_edit_keeps_its_account() {
        let usd = Currency::new("USD").unwrap();
        assert_eq!(amount_currency((1, usd), None), usd, "new entries take the account's currency");
        assert_eq!(amount_currency((1, Currency::EUR), Some((1, usd))), usd, "an edit keeps its own currency");
        assert_eq!(amount_currency((2, Currency::EUR), Some((1, usd))), Currency::EUR, "a move takes the new one");
    }
}
