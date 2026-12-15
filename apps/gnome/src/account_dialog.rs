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
// typed then. These decisions are GTK-free functions with tests below.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_core::depot::account_type_change;
use kontofux_core::{sepa, Account, AccountType, Date, Money, NumberFormat};

use crate::amount_entry::connect_amount_with_currency_row;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::style;
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text, parse_currency};
use kontofux_app::bank_facts::{self, BankFact};
use kontofux_app::dates;
use kontofux_app::i18n::gettext_noop;
use kontofux_app::payment_form::iban_problem;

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

/// What the Type row offers an account: the types it may change to (see
/// `account_type_change`), whether it can change at all, and why not or
/// what it can't become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TypeChoices {
    pub(crate) types: Vec<AccountType>,
    pub(crate) sensitive: bool,
    pub(crate) subtitle: Option<String>,
}

/// The Type row of a new account (`current` `None`) or of one of type
/// `current` with or without transactions and securities entries.
pub(crate) fn type_choices(current: Option<AccountType>, has_transactions: bool, has_entries: bool) -> TypeChoices {
    let types: Vec<AccountType> = ACCOUNT_TYPES
        .iter()
        .map(|(account_type, _)| *account_type)
        .filter(|target| {
            current.is_none_or(|current| account_type_change(current, *target, has_transactions, has_entries).is_ok())
        })
        .collect();
    let subtitle = match current {
        Some(AccountType::Depot) if has_entries => Some(gettext("A securities account with entries keeps its type.")),
        Some(current) if current != AccountType::Depot && has_transactions => {
            Some(gettext("Only an account without transactions can become a securities account."))
        }
        _ => None,
    };
    TypeChoices { sensitive: types.len() > 1, types, subtitle }
}

/// What the user confirms before a securities account of `current` type
/// becomes one of `target` type: that its `snapshots` records of holdings
/// and prices are deleted with the change; `None` if nothing is lost.
pub(crate) fn type_change_warning(current: AccountType, target: AccountType, snapshots: usize) -> Option<String> {
    if current != AccountType::Depot || target == AccountType::Depot || snapshots == 0 {
        return None;
    }
    let n = u32::try_from(snapshots).unwrap_or(u32::MAX);
    Some(
        ngettext(
            "Its record of holdings and prices will be deleted.",
            "Its {n} records of holdings and prices will be deleted.",
            n,
        )
        .replace("{n}", &snapshots.to_string()),
    )
}

/// Where a new account goes unless the user picks a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupDefault {
    /// The Group row's first choice, as the dialog opens.
    First,
    /// The existing group at this index.
    Existing(u32),
    /// A new group of this name.
    New(String),
}

/// The group a new account of `account_type` goes to by default: a
/// securities account to the first of `names` (an "Investments" group,
/// translated first) that exists, else to a new group of the first name;
/// other types to the first group (also after the type was a securities
/// account for a moment).
pub(crate) fn default_group(account_type: AccountType, existing: &[String], names: &[&str]) -> GroupDefault {
    if account_type != AccountType::Depot {
        return GroupDefault::First;
    }
    let found = names.iter().find_map(|name| existing.iter().position(|group| group == name));
    match (found.and_then(|index| u32::try_from(index).ok()), names.first()) {
        (Some(index), _) => GroupDefault::Existing(index),
        (None, Some(name)) => GroupDefault::New(name.to_string()),
        (None, None) => GroupDefault::First,
    }
}

/// Whether an account of `account_type` has a reference account to
/// choose: a securities account's clearing account, a savings account's
/// account to transfer to.
pub(crate) fn has_reference(account_type: AccountType) -> bool {
    matches!(account_type, AccountType::Depot | AccountType::Savings)
}

/// What the Reference Account row says it is for an account of
/// `account_type` (see [`has_reference`]).
pub(crate) fn reference_subtitle(account_type: AccountType) -> String {
    match account_type {
        AccountType::Savings => gettext("Where transfers from this account go"),
        AccountType::Depot
        | AccountType::Checking
        | AccountType::CreditCard
        | AccountType::Cash
        | AccountType::Loan
        | AccountType::Investment => gettext("Where its money moves to and from"),
    }
}

/// An account that can be another's reference account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReferenceCandidate {
    pub(crate) id: u64,
    /// "Giro (Bank)".
    pub(crate) label: String,
    pub(crate) account_type: AccountType,
}

/// The Reference Account row's choices for the account `own` (`None`: a
/// new one): none, then every other account that isn't a securities
/// account.
pub(crate) fn reference_choices(candidates: &[ReferenceCandidate], own: Option<u64>) -> Vec<(Option<u64>, String)> {
    std::iter::once((None, gettext("None")))
        .chain(
            candidates
                .iter()
                .filter(|candidate| Some(candidate.id) != own && candidate.account_type != AccountType::Depot)
                .map(|candidate| (Some(candidate.id), candidate.label.clone())),
        )
        .collect()
}

/// What the account edited holds, for the rules of its Type and Balance
/// rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AccountFacts {
    pub(crate) has_transactions: bool,
    /// Entries, snapshots or dividends of a securities account.
    pub(crate) has_depot_data: bool,
    /// Entries of a securities account: it keeps its type then.
    pub(crate) has_entries: bool,
    /// A securities account whose holdings are valued: its balance is
    /// their value.
    pub(crate) has_valuation: bool,
    pub(crate) reference: Option<u64>,
}

/// Why the balance rows can't be edited, `None` if they can: a securities
/// account's value comes from its valued holdings.
pub(crate) fn balance_lock(account_type: AccountType, facts: AccountFacts) -> Option<String> {
    (account_type == AccountType::Depot && facts.has_valuation)
        .then(|| gettext("The value comes from the holdings and their prices."))
}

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
    /// The chosen reference account, for a type that has one (see
    /// [`has_reference`]).
    pub reference_account: Option<u64>,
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
        pub reference_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub group_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub balance_group: TemplateChild<adw::PreferencesGroup>,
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

        /// Group names shown in `group_row`, in the same order as its
        /// model, so a selected index can be turned back into a name.
        pub(crate) existing_groups: RefCell<Vec<String>>,

        /// How the balances are shown and read.
        pub(crate) number_format: Cell<NumberFormat>,

        /// The types `type_row` offers, in its order.
        pub(crate) types: RefCell<Vec<kontofux_core::AccountType>>,

        /// The accounts `reference_row` offers, in its order.
        pub(crate) references: RefCell<Vec<Option<u64>>>,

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
    pub(crate) fn new_for_create(
        existing_groups: &[String],
        references: &[ReferenceCandidate],
        format: NumberFormat,
    ) -> Self {
        let dialog: Self = glib::Object::builder().build();
        dialog.setup(existing_groups, None, AccountFacts::default(), references, format);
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

        let own = editing.map(|(account, _)| account.id);
        let reference_choices = reference_choices(references, own);
        let reference_labels: Vec<&str> = reference_choices.iter().map(|(_, label)| label.as_str()).collect();
        imp.reference_row.set_model(Some(&gtk::StringList::new(&reference_labels)));
        imp.reference_row.set_expression(Some(crate::widgets::string_expression()));
        let reference_index =
            reference_choices.iter().position(|(id, _)| *id == facts.reference && facts.reference.is_some());
        imp.reference_row.set_selected(reference_index.unwrap_or(0) as u32);
        imp.references.replace(reference_choices.into_iter().map(|(id, _)| id).collect());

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

        self.show_type_rows();
        let dialog = self.downgrade();
        imp.type_row.connect_selected_notify(move |_| {
            if let Some(dialog) = dialog.upgrade() {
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

    /// Shows the rows the chosen type has: the Reference Account row, and
    /// the balance rows unless the value comes from the holdings.
    fn show_type_rows(&self) {
        let imp = self.imp();
        let account_type = self.selected_type();
        imp.reference_row.set_visible(has_reference(account_type));
        imp.reference_row.set_subtitle(&reference_subtitle(account_type));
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
        let reference_account = imp.references.borrow().get(imp.reference_row.selected() as usize).copied().flatten();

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

    #[test]
    fn a_new_securities_account_goes_to_the_investments_group() {
        let groups = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let names = ["Geldanlagen", "Investments"];
        let cases = [
            (AccountType::Depot, groups(&["Bank", "Geldanlagen"]), GroupDefault::Existing(1)),
            (AccountType::Depot, groups(&["Investments", "Bank"]), GroupDefault::Existing(0)),
            (AccountType::Depot, groups(&["Investments", "Geldanlagen"]), GroupDefault::Existing(1)),
            (AccountType::Depot, groups(&["Bank"]), GroupDefault::New("Geldanlagen".into())),
            (AccountType::Depot, groups(&[]), GroupDefault::New("Geldanlagen".into())),
            // Another type (also after a securities account was chosen)
            // goes back to where the dialog started.
            (AccountType::Savings, groups(&["Bank", "Investments"]), GroupDefault::First),
            (AccountType::Checking, groups(&["Bank", "Geldanlagen"]), GroupDefault::First),
            (AccountType::Checking, groups(&[]), GroupDefault::First),
        ];
        for (account_type, existing, expected) in cases {
            assert_eq!(default_group(account_type, &existing, &names), expected, "{account_type:?} {existing:?}");
        }
    }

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

    #[test]
    fn an_account_can_become_a_securities_account_only_without_transactions() {
        use AccountType::{Checking, Depot};
        let all: Vec<AccountType> = ACCOUNT_TYPES.iter().map(|(t, _)| *t).collect();
        let without_depot: Vec<AccountType> = all.iter().copied().filter(|t| *t != Depot).collect();
        let cases = [
            (None, true, true, all.clone(), true, false),
            (Some(Checking), false, false, all.clone(), true, false),
            (Some(Checking), true, false, without_depot, true, true),
            (Some(Depot), false, false, all.clone(), true, false),
            (Some(Depot), false, true, vec![Depot], false, true),
        ];
        for (current, transactions, entries, types, sensitive, explained) in cases {
            let choices = type_choices(current, transactions, entries);
            assert_eq!(choices.types, types, "{current:?} {transactions} {entries}");
            assert_eq!(choices.sensitive, sensitive, "{current:?}");
            assert_eq!(choices.subtitle.is_some(), explained, "{current:?}");
        }
    }

    #[test]
    fn converting_a_securities_account_back_names_the_records_it_deletes() {
        use AccountType::{Checking, Depot, Savings};
        assert_eq!(type_change_warning(Depot, Depot, 3), None, "no change");
        assert_eq!(type_change_warning(Checking, Savings, 3), None, "no securities account");
        assert_eq!(type_change_warning(Depot, Checking, 0), None, "nothing to delete");
        assert_eq!(
            type_change_warning(Depot, Checking, 1).as_deref(),
            Some("Its record of holdings and prices will be deleted.")
        );
        assert_eq!(
            type_change_warning(Depot, Savings, 52).as_deref(),
            Some("Its 52 records of holdings and prices will be deleted.")
        );
    }

    #[test]
    fn a_reference_account_is_any_other_account_but_a_securities_account() {
        let candidate = |id, account_type| ReferenceCandidate { id, label: format!("Account {id}"), account_type };
        let candidates = [
            candidate(1, AccountType::Checking),
            candidate(2, AccountType::Depot),
            candidate(3, AccountType::Savings),
            candidate(4, AccountType::Cash),
        ];
        let ids = |own| reference_choices(&candidates, own).into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(Some(3)), [None, Some(1), Some(4)]);
        assert_eq!(ids(None), [None, Some(1), Some(3), Some(4)]);
        assert_eq!(reference_choices(&candidates, None)[1].1, "Account 1");
        let with_reference: Vec<AccountType> =
            ACCOUNT_TYPES.iter().map(|(t, _)| *t).filter(|t| has_reference(*t)).collect();
        assert_eq!(with_reference, [AccountType::Savings, AccountType::Depot]);
    }

    #[test]
    fn the_reference_row_says_what_the_reference_is_for() {
        assert_eq!(reference_subtitle(AccountType::Savings), "Where transfers from this account go");
        assert_eq!(reference_subtitle(AccountType::Depot), "Where its money moves to and from");
    }

    #[test]
    fn a_valued_securities_account_s_balance_is_locked() {
        let valued = AccountFacts { has_valuation: true, ..AccountFacts::default() };
        assert!(balance_lock(AccountType::Depot, valued).is_some());
        assert_eq!(balance_lock(AccountType::Depot, AccountFacts::default()), None);
        assert_eq!(balance_lock(AccountType::Checking, valued), None);
    }
}
