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
// populate its Group dropdown, the accounts that can be its reference
// account and, when editing, what the account holds (see `AccountFacts`),
// and reports the finished result via a plain callback rather than a full
// GObject signal, since nothing outside this dialog needs to observe it.
//
// A securities account's type rules (`kontofux_core::depot::
// account_type_change`) decide which types the Type row offers; its value
// comes from its holdings once they are valued, so its balance can't be
// typed then. These decisions are `kontofux_app::account_dialog`.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_core::{sepa, Account, AccountType, CardPayment, NumberFormat};

use crate::amount_entry::connect_amount_with_currency_row;
use crate::date_row::DateRow;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::style;
use kontofux_app::account_dialog::{
    balance_lock, card_payment, day_choices, default_group, has_reference, reference_choices, reference_subtitle,
    reference_title, type_choices, AccountDraft, AccountFacts, GroupDefault, NextDebit, ReferenceCandidate,
    ACCOUNT_TYPES,
};
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text, parse_currency};
use kontofux_app::bank_facts::{self, BankFact};
use kontofux_app::date_row::DateRules;
use kontofux_app::payment_form::iban_problem;

/// Callback run once the user successfully submits the dialog.
type OnSubmit = Box<dyn Fn(AccountDraft)>;

/// Tells the next debit of a credit card paid from this account like this.
type OnCardDays = Box<dyn Fn(Option<u64>, Option<CardPayment>) -> NextDebit>;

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
        pub reference_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub group_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub balance_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub card_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub statement_day_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub debit_day_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub next_debit_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub card_hint_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub facts_group: TemplateChild<adw::PreferencesGroup>,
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

        /// `balance_date_row` as a row for a date.
        pub(crate) balance_date: OnceCell<Rc<DateRow>>,

        /// Group names shown in `group_row`, in the same order as its
        /// model, so a selected index can be turned back into a name.
        pub(crate) existing_groups: RefCell<Vec<String>>,

        /// How the balances are shown and read.
        pub(crate) number_format: Cell<NumberFormat>,

        /// The types `type_row` offers, in its order.
        pub(crate) types: RefCell<Vec<kontofux_core::AccountType>>,

        /// The accounts `reference_row` offers, in its order, and those it
        /// can offer the edited account, by type.
        pub(crate) references: RefCell<Vec<Option<u64>>>,
        pub(crate) candidates: RefCell<Vec<super::ReferenceCandidate>>,
        pub(crate) own: Cell<Option<u64>>,

        /// What the edited account holds.
        pub(crate) facts: Cell<super::AccountFacts>,

        /// Whether an existing account is edited.
        pub(crate) editing: Cell<bool>,

        /// The user picked the group (a new account's default group then
        /// stays as picked), and whether the dialog is picking it.
        pub(crate) group_chosen: Cell<bool>,
        pub(crate) choosing_group: Cell<bool>,
        /// The new group's name is the default's, not the user's.
        pub(crate) group_name_defaulted: Cell<bool>,

        /// The edited account's stored IBAN: as shown in `iban_row` (plain,
        /// see `crate::iban_text`) and as stored.
        pub(crate) original_iban: RefCell<Option<(String, String)>>,

        pub(crate) on_submit: RefCell<Option<OnSubmit>>,
        pub(crate) on_card_days: RefCell<Option<OnCardDays>>,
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

    impl KontofuxAccountDialog {
        pub(crate) fn balance_date(&self) -> &DateRow {
            self.balance_date.get_or_init(|| {
                // A balance can't be known for a day still to come; a future
                // date would also make every later sync or import look older.
                let too_late = gettext("The balance date can't be in the future.");
                let rules = DateRules::new(&gettext("Balance date")).until(|today| today, &too_late);
                DateRow::around(&self.balance_date_row, rules, "")
            })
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
    /// order) plus a "New Group…" option in the Group dropdown. With
    /// `chosen_group`, the index of one of them, that one is selected,
    /// whatever type the account gets. Balances are shown and read in `format`.
    pub(crate) fn new_for_create(
        existing_groups: &[String],
        chosen_group: Option<usize>,
        references: &[ReferenceCandidate],
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(existing_groups, None, AccountFacts::default(), references, format);
        if let Some(index) = chosen_group.and_then(|index| u32::try_from(index).ok()) {
            // The user's choice: the type doesn't change it any more.
            dialog.imp().group_row.set_selected(index);
            dialog.imp().group_chosen.set(true);
        }
        dialog
    }

    /// An "Edit Account" dialog pre-filled from `account`'s current values
    /// (a member of the group named `current_group_name`), exposing every
    /// field on it (unlike the create dialog, which only shows the subset
    /// worth typing in by hand for a brand new account), and `said`, what
    /// the bank says about it.
    pub(crate) fn new_for_edit(
        account: &Account,
        current_group_name: &str,
        existing_groups: &[String],
        facts: AccountFacts,
        references: &[ReferenceCandidate],
        said: &bank_facts::BankFacts,
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(existing_groups, Some((account, current_group_name)), facts, references, format);
        dialog.show_facts(said);
        dialog
    }

    /// Lists what the bank says about the account, to read and copy.
    fn show_facts(&self, said: &bank_facts::BankFacts) {
        let group = &self.imp().facts_group;
        group.set_visible(!said.facts.is_empty());
        group.set_plain_description(&said.as_of.as_deref().map(bank_facts::as_of).unwrap_or_default());
        said.facts.iter().for_each(|fact| group.add(&fact_row(fact)));
    }

    /// Registers `f` to run once the user successfully submits the form.
    /// The dialog closes itself right after.
    pub(crate) fn connect_submit(&self, f: impl Fn(AccountDraft) + 'static) {
        self.imp().on_submit.replace(Some(Box::new(f)));
    }

    /// Has `f` tell the next debit of the edited credit card, now and
    /// whenever what it is paid from or its days change; without it, or if it
    /// tells none, there is no row for it.
    pub(crate) fn connect_card_days(&self, f: impl Fn(Option<u64>, Option<CardPayment>) -> NextDebit + 'static) {
        self.imp().on_card_days.replace(Some(Box::new(f)));
        self.show_next_debit();
    }

    fn setup(
        &self,
        existing_groups: &[String],
        editing: Option<(&Account, &str)>,
        facts: AccountFacts,
        references: &[ReferenceCandidate],
        format: NumberFormat,
    ) {
        let imp = self.imp();
        crate::iban_text::connect_entry(&imp.iban_row, |_| true);
        imp.number_format.set(format);
        imp.existing_groups.replace(existing_groups.to_vec());
        imp.facts.set(facts);
        imp.editing.set(editing.is_some());

        let current = editing.map(|(account, _)| account.account_type);
        let choices = type_choices(current, facts.has_transactions, facts.has_entries);
        let type_labels: Vec<String> = choices
            .types
            .iter()
            .filter_map(|t| ACCOUNT_TYPES.iter().find(|(offered, _)| offered == t))
            .map(|(_, label)| gettext(*label))
            .collect();
        let type_items: Vec<&str> = type_labels.iter().map(String::as_str).collect();
        imp.type_row.set_model(Some(&gtk::StringList::new(&type_items)));
        imp.type_row.set_sensitive(choices.sensitive);
        if let Some(subtitle) = &choices.subtitle {
            imp.type_row.set_subtitle(subtitle);
        }
        imp.types.replace(choices.types);

        imp.own.set(editing.map(|(account, _)| account.id));
        imp.candidates.replace(references.to_vec());
        imp.reference_row.set_expression(Some(crate::widgets::string_expression()));

        let days = day_choices();
        let days: Vec<&str> = days.iter().map(String::as_str).collect();
        let stored = facts.card_payment;
        let statement_day = stored.map_or(0, |payment| payment.statement_day);
        let debit_day = stored.and_then(|payment| payment.debit_day).unwrap_or(0);
        for (row, day) in [(&*imp.statement_day_row, statement_day), (&*imp.debit_day_row, debit_day)] {
            row.set_model(Some(&gtk::StringList::new(&days)));
            row.set_selected(u32::from(day));
        }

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
        imp.balance_date();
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
                imp.balance_date().set_date(account.balance_date);
                imp.owner_row.set_text(account.owner.as_deref().unwrap_or_default());
                imp.comment_row.set_text(account.comment.as_deref().unwrap_or_default());
                imp.currency_row.set_text(account.currency().as_str());
                imp.iban_row.set_text(account.iban.as_deref().unwrap_or_default());
                let shown = optional_text(&imp.iban_row);
                imp.original_iban.replace(shown.zip(account.iban.clone()));
                imp.bic_row.set_text(account.bic.as_deref().unwrap_or_default());
                imp.account_number_row.set_text(account.account_number.as_deref().unwrap_or_default());
                imp.bank_code_row.set_text(account.bank_code.as_deref().unwrap_or_default());

                let type_index = imp.types.borrow().iter().position(|t| *t == account.account_type).unwrap_or(0);
                imp.type_row.set_selected(type_index as u32);
                // Its currency is that of its entries and holdings.
                imp.currency_row.set_sensitive(!facts.has_depot_data);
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

        self.show_references(facts.reference);
        self.show_type_rows();
        for row in [&*imp.reference_row, &*imp.statement_day_row, &*imp.debit_day_row] {
            let dialog = self.downgrade();
            row.connect_selected_notify(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.show_next_debit();
                }
            });
        }
        let dialog = self.downgrade();
        imp.type_row.connect_selected_notify(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.show_references(dialog.selected_reference());
                dialog.show_type_rows();
                dialog.apply_default_group();
            }
        });

        let dialog = self.downgrade();
        imp.new_group_row.connect_changed(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                let imp = dialog.imp();
                if !imp.choosing_group.get() {
                    imp.group_chosen.set(true);
                }
            }
        });
        let new_group_row = imp.new_group_row.clone();
        let dialog = self.downgrade();
        imp.group_row.connect_selected_notify(move |row| {
            new_group_row.set_visible(row.selected() == new_group_index);
            if let Some(dialog) = dialog.upgrade() {
                let imp = dialog.imp();
                if !imp.choosing_group.get() {
                    imp.group_chosen.set(true);
                }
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

    /// The type chosen in the Type row.
    fn selected_type(&self) -> AccountType {
        let imp = self.imp();
        imp.types.borrow().get(imp.type_row.selected() as usize).copied().unwrap_or(AccountType::Checking)
    }

    /// The account chosen in the Reference Account row.
    fn selected_reference(&self) -> Option<u64> {
        let imp = self.imp();
        imp.references.borrow().get(imp.reference_row.selected() as usize).copied().flatten()
    }

    /// Offers the reference accounts the chosen type can have, with `chosen`
    /// selected if it is one of them.
    fn show_references(&self, chosen: Option<u64>) {
        let imp = self.imp();
        let stored = imp.facts.get().reference;
        let choices = reference_choices(&imp.candidates.borrow(), imp.own.get(), self.selected_type(), stored);
        let labels: Vec<&str> = choices.iter().map(|(_, label)| label.as_str()).collect();
        let index = choices.iter().position(|(id, _)| *id == chosen).unwrap_or(0);
        let model = gtk::StringList::new(&labels);
        imp.references.replace(choices.into_iter().map(|(id, _)| id).collect());
        imp.reference_row.set_model(Some(&model));
        imp.reference_row.set_selected(u32::try_from(index).unwrap_or(0));
    }

    /// How the credit card is paid with the days chosen.
    fn selected_card_payment(&self) -> Option<CardPayment> {
        let imp = self.imp();
        let stored = imp.facts.get().card_payment;
        card_payment(imp.statement_day_row.selected(), imp.debit_day_row.selected(), stored)
    }

    /// Says when and what the credit card debits next.
    pub(crate) fn show_next_debit(&self) {
        let imp = self.imp();
        let payment = self.selected_card_payment();
        // Without a statement day there is no bill to debit.
        imp.debit_day_row.set_sensitive(payment.is_some());
        let next = imp.on_card_days.borrow().as_ref().map(|tell| tell(self.selected_reference(), payment));
        let next = next.unwrap_or_default();
        imp.next_debit_row.set_visible(next.debit.is_some());
        imp.next_debit_row.set_subtitle(next.debit.as_deref().unwrap_or_default());
        style::mark_negative(&*imp.next_debit_row, next.negative);
        imp.card_hint_row.set_visible(next.hint.is_some());
        imp.card_hint_row.set_title(next.hint.as_deref().unwrap_or_default());
    }

    /// Shows the rows the chosen type has: the Reference Account row, a credit
    /// card's days, and the balance rows unless the value comes from the holdings.
    fn show_type_rows(&self) {
        let imp = self.imp();
        let account_type = self.selected_type();
        imp.reference_row.set_visible(has_reference(account_type));
        imp.reference_row.set_title(&reference_title(account_type));
        imp.reference_row.set_subtitle(&reference_subtitle(account_type));
        imp.card_group.set_visible(account_type == AccountType::CreditCard);
        self.show_next_debit();
        let lock = balance_lock(account_type, imp.facts.get());
        for row in [&*imp.balance_row, &*imp.balance_date_row] {
            row.set_sensitive(lock.is_none());
        }
        imp.available_balance_row.set_visible(imp.editing.get() && account_type != AccountType::Depot);
        imp.balance_group.set_plain_description(lock.as_deref().unwrap_or_default());
    }

    /// Puts a new securities account into the "Investments" group, and an
    /// account of another type back into the first group (see
    /// [`default_group`]), unless the user picked a group.
    fn apply_default_group(&self) {
        let imp = self.imp();
        if imp.editing.get() || imp.group_chosen.get() {
            return;
        }
        let investments = gettext("Investments");
        let default =
            default_group(self.selected_type(), &imp.existing_groups.borrow(), &[&investments, "Investments"]);
        imp.choosing_group.set(true);
        match default {
            GroupDefault::First => self.select_existing_group(0),
            GroupDefault::Existing(index) => self.select_existing_group(index),
            GroupDefault::New(name) => {
                let new_group_index = u32::try_from(imp.existing_groups.borrow().len()).unwrap_or(u32::MAX);
                imp.group_row.set_selected(new_group_index);
                imp.new_group_row.set_text(&name);
                imp.group_name_defaulted.set(true);
            }
        }
        imp.choosing_group.set(false);
    }

    /// Selects the group row's choice `index`, and forgets a new group's
    /// name the dialog filled in.
    fn select_existing_group(&self, index: u32) {
        let imp = self.imp();
        imp.group_row.set_selected(index);
        if imp.group_name_defaulted.replace(false) {
            imp.new_group_row.set_text("");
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

        let balance_date = match imp.balance_date().read() {
            Ok(date) => date,
            Err(problem) => {
                self.show_error(&problem);
                return;
            }
        };

        // Imports find the account by its IBAN: a typo would make them
        // report "No account matches". An IBAN left as it was stored (from
        // the bank, a statement or the demo data) is kept as it is, so
        // editing anything else never fails over it.
        let typed = optional_text(&imp.iban_row);
        let original = imp.original_iban.borrow().clone();
        let checked = match (typed, original) {
            (Some(typed), Some((shown, stored))) if typed == shown => Ok(Some(stored)),
            (typed, _) => typed.map(|text| sepa::validate_any_iban(&text)).transpose(),
        };
        let iban = match checked {
            Ok(iban) => iban,
            Err(error) => {
                self.show_error(&iban_problem(error));
                imp.iban_row.grab_focus();
                return;
            }
        };

        let account_type = self.selected_type();
        let reference_account = self.selected_reference();
        let card_payment = self.selected_card_payment().filter(|_| account_type == AccountType::CreditCard);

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
            reference_account,
            card_payment,
        };

        if let Some(callback) = imp.on_submit.borrow_mut().take() {
            callback(draft);
        }
        self.close();
    }
}

/// A row showing what the bank says.
fn fact_row(fact: &BankFact) -> adw::ActionRow {
    let row = plain_text::action_row(&fact.title, &fact.value);
    row.set_subtitle_selectable(true);
    row.add_css_class("property");
    style::mark_negative(&row, fact.negative);
    row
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
    use super::*;

    /// The template has a credit card's rows (a missing one would end the app
    /// when the dialog opens), and they fit in German, too. (Tests have no
    /// resources: the template is built as a plain dialog.)
    #[test]
    fn a_credit_card_s_rows_are_there_and_fit() {
        crate::display_test::with_gtk(|| {
            let ui = include_str!("../resources/account-dialog.ui")
                .replace(
                    "<template class=\"KontofuxAccountDialog\" parent=\"AdwDialog\">",
                    "<object class=\"AdwDialog\">",
                )
                .replace("</template>", "</object>");
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                for german in [false, true] {
                    let builder = gtk::Builder::from_string(&ui);
                    let combo = |name: &str| builder.object::<adw::ComboRow>(name).expect(name);
                    let paid_from = combo("reference_row");
                    paid_from.set_title(&reference_title(AccountType::CreditCard));
                    paid_from.set_subtitle(&reference_subtitle(AccountType::CreditCard));
                    paid_from.set_visible(true);
                    let days = day_choices();
                    let days: Vec<&str> = days.iter().map(String::as_str).collect();
                    let day_rows = [combo("statement_day_row"), combo("debit_day_row")];
                    day_rows.iter().for_each(|row| row.set_model(Some(&gtk::StringList::new(&days))));
                    let next: adw::ActionRow = builder.object("next_debit_row").expect("next_debit_row");
                    next.set_subtitle("About 1.234,56 € on 2 Dec");
                    next.set_visible(true);
                    let hint: adw::ActionRow = builder.object("card_hint_row").expect("card_hint_row");
                    hint.set_title(
                        "Only a bill paid in full from a checking account in the card’s currency can be foreseen.",
                    );
                    hint.set_visible(true);
                    let group: adw::PreferencesGroup = builder.object("card_group").expect("card_group");
                    assert!(!group.get_visible(), "only for a credit card");
                    group.set_visible(true);
                    let rows = [paid_from.upcast_ref::<gtk::Widget>(), group.upcast_ref()];
                    for row in rows {
                        if german {
                            crate::display_test::show_german(row);
                        }
                        let least = row.measure(gtk::Orientation::Horizontal, -1).0;
                        assert!(least <= 360 - 2 * 12, "german {german} {scale} {}: {least}", row.widget_name());
                    }
                }
            }
        });
    }

    /// A long product name or several interest rates go on on further lines.
    #[test]
    fn what_the_bank_says_fits_the_least_window() {
        crate::display_test::with_gtk(|| {
            let fact = |title: &str, value: &str| BankFact { title: title.into(), value: value.into(), negative: true };
            let facts = [
                fact("Overdraft Beyond the Credit Line", "1.234.567,89 €"),
                fact("Limit for Instant Transfers", "100.000,00 € per month"),
                fact("Account Product", "Sparkassen-Girokonto Komfort Online mit Dispositionskredit"),
                fact("Interest Rates", "Dispositionskredit: 9,75 % (up to 2.000,00 €)\nAs of 2026-12-10"),
            ];
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                for language in ["English", "German"] {
                    for fact in &facts {
                        let row = fact_row(fact);
                        if language == "German" {
                            crate::display_test::show_german(row.upcast_ref());
                        }
                        let room = 360 - 2 * 12;
                        let least = row.measure(gtk::Orientation::Horizontal, -1).0;
                        assert!(least <= room, "{language} {scale} {}: {least}", fact.title);
                        for room in [room, 396] {
                            let needless = crate::display_test::needless_breaks(&row, room);
                            assert!(needless.is_empty(), "{language} {scale} {room}: {needless:?}");
                        }
                    }
                }
            }
        });
    }
}
