/* database.rs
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

use std::collections::{BTreeMap, HashSet};
use std::hash::BuildHasher;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::contacts::Contact;
use crate::demo_data;
use crate::depot::{DepotSettings, DepotSnapshot, Security, SecurityEntry};
use crate::import::{ImportBatch, SavedImportProfile};
use crate::model::ReferenceChoice;
use crate::plugins::PluginRegistry;
use crate::reports::{default_categories, Budget, CategoryRule, ReportSettings, RuleCondition};
use crate::sepa::normalize_iban;
use crate::MAX_BALANCE_POINTS;
use crate::{
    Account, AccountGroup, AccountLink, AccountType, Attachment, BackendId, BackendState, BalancePeriod, BalancePoint,
    BankConnection, BankExtras, Category, Currency, Date, DismissedBooking, Money, MoneyError, PaymentOrder,
    StatementRecord, Transaction, TransactionSource, Transactions,
};
use kontofux_model::money::CurrencyTotals;

/// What deleting an account takes with it (see [`Database::remove_account`]
/// and [`Database::account_deletion`]), for telling the user beforehand.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AccountDeletion {
    pub transactions: usize,
    /// Stored documents: bank statements and files attached to its
    /// transactions.
    pub documents: usize,
    /// Linked to an account at a bank.
    pub linked: bool,
    pub payment_orders: usize,
    /// A securities account's purchases, sales, transfers and splits.
    pub security_entries: usize,
    /// A securities account's recorded holdings (statements and prices).
    pub depot_snapshots: usize,
}

/// The plaintext contents of a Kontofux database: the current schema's root
/// type (see `crate::schema`). Part of the on-disk format, like every type
/// in `crate::model`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Database {
    pub account_groups: Vec<AccountGroup>,
    /// Shared between copies of the database (see [`Transactions`]).
    pub transactions: Transactions,
    /// Changed only through the methods of `crate::reports` (like the three
    /// fields after it).
    pub(crate) categories: Vec<Category>,
    pub(crate) category_rules: Vec<CategoryRule>,
    pub(crate) budgets: Vec<Budget>,
    pub(crate) report_settings: ReportSettings,
    pub bank_connections: Vec<BankConnection>,
    pub account_links: Vec<AccountLink>,
    /// Changed only through the methods of `crate::payments`.
    pub(crate) payment_orders: Vec<PaymentOrder>,
    pub attachments: Vec<Attachment>,
    /// Persistent data of the banking backends in use, at most one entry
    /// per backend and login (see [`Self::set_backend_state`]).
    pub backend_states: Vec<BackendState>,
    /// Bank bookings the user deleted, so they don't come back (see
    /// [`Self::remove_transaction`]); a bounded number per account, the
    /// most recent bookings.
    pub dismissed_bookings: Vec<DismissedBooking>,
    /// The next id of each kind of entity.
    pub next_ids: IdCounters,
    /// Changed only through the methods of `crate::depot` (like the three
    /// fields after it).
    pub(crate) securities: Vec<Security>,
    /// At most one per depot account.
    pub(crate) depot_settings: Vec<DepotSettings>,
    /// Sorted by account and day, one per day and account.
    pub(crate) depot_snapshots: Vec<DepotSnapshot>,
    pub(crate) security_entries: Vec<SecurityEntry>,
    /// The address book. Changed only through the methods of
    /// `crate::contacts`.
    pub(crate) contacts: Vec<Contact>,
    /// What the banks' statements say beyond their transactions.
    pub(crate) statement_records: Vec<StatementRecord>,
    /// The records of imports, oldest first (see `crate::import`).
    pub(crate) import_batches: Vec<ImportBatch>,
    /// The user's saved ways to read table files.
    pub(crate) import_profiles: Vec<SavedImportProfile>,
    /// The plugins the user allowed (see `crate::plugins`).
    pub(crate) plugins: PluginRegistry,
}

/// For each kind of entity, one above the highest id ever handed out.
/// Persisted, so that deleting the newest entity never makes its id
/// available again: a reused id would silently inherit everything that
/// still refers to the old one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdCounters {
    pub(crate) account: u64,
    pub(crate) group: u64,
    pub(crate) transaction: u64,
    pub(crate) attachment: u64,
    pub(crate) payment_order: u64,
    pub(crate) bank_connection: u64,
    pub(crate) category: u64,
    pub(crate) rule: u64,
    pub(crate) budget: u64,
    pub(crate) other_account: u64,
    pub(crate) security: u64,
    pub(crate) security_entry: u64,
    pub(crate) contact: u64,
    pub(crate) import_batch: u64,
    pub(crate) import_profile: u64,
}

/// The id to hand out next: above every id in `in_use` (also covers
/// entities added without a counter, e.g. by tests) and never below
/// `counter`. Ids near `u64::MAX` only come from a hand-made file; there
/// the last id is reused rather than wrapping around to 0.
pub(crate) fn next_free_id(counter: u64, in_use: impl Iterator<Item = u64>) -> u64 {
    in_use.max().map_or(1, |max| max.saturating_add(1)).max(counter).max(1)
}

/// Hands out [`next_free_id`] and moves `counter` past it.
pub(crate) fn allocate_id(counter: &mut u64, in_use: impl Iterator<Item = u64>) -> u64 {
    let id = next_free_id(*counter, in_use);
    *counter = id.saturating_add(1);
    id
}

/// Why a group name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupNameError {
    UnknownGroup,
    /// Empty or only whitespace.
    Empty,
    /// Another group has this name; groups are chosen by name, so names
    /// must be unique.
    Taken,
}

impl std::fmt::Display for GroupNameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            GroupNameError::UnknownGroup => "no such group",
            GroupNameError::Empty => "the group name is empty",
            GroupNameError::Taken => "another group has this name",
        })
    }
}

impl std::error::Error for GroupNameError {}

/// Why an account or a group couldn't be placed somewhere else, or a group
/// not be removed. Nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeError {
    UnknownAccount,
    UnknownGroup,
    /// The account or group to place it before isn't there (any more).
    UnknownPlace,
    /// Only a group without accounts can be removed.
    GroupNotEmpty,
}

impl std::fmt::Display for ArrangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ArrangeError::UnknownAccount => "no such account",
            ArrangeError::UnknownGroup => "no such group",
            ArrangeError::UnknownPlace => "nothing there to place it before",
            ArrangeError::GroupNotEmpty => "the group has accounts",
        })
    }
}

impl std::error::Error for ArrangeError {}

/// Why a reference account was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceAccountError {
    UnknownAccount,
    /// A reference account must be another account that isn't a
    /// securities account.
    InvalidReference,
}

impl std::fmt::Display for ReferenceAccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ReferenceAccountError::UnknownAccount => "no such account",
            ReferenceAccountError::InvalidReference => "not a valid reference account",
        })
    }
}

impl std::error::Error for ReferenceAccountError {}

/// Why [`Database::set_same_as`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameAsError {
    UnknownAccount,
    /// The original must be another account that is no copy itself, and
    /// an account with copies can't become one.
    InvalidOriginal,
}

impl std::fmt::Display for SameAsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SameAsError::UnknownAccount => "no such account",
            SameAsError::InvalidOriginal => "not an account it can be a copy of",
        })
    }
}

impl std::error::Error for SameAsError {}

/// Whether an amount is added to or removed from an account's balance.
#[derive(Clone, Copy)]
enum BalanceEffect {
    Add,
    Remove,
}

impl Database {
    /// A freshly created database, pre-populated with starter accounts,
    /// transactions and categories so a new user has something to explore.
    /// Only ever used for development/demo runs (see `storage::create`'s
    /// `demo_data_until` parameter) — a real user's brand new database
    /// should not silently contain fake accounts and transactions.
    ///
    /// The demo history ends on `today`.
    pub(crate) fn seeded(today: Date) -> Self {
        let mut database = Database::empty();
        database.account_groups = demo_data::seed_account_groups();
        database.transactions = demo_data::seed_transactions(&database.categories, today).into();
        demo_data::seed_budgets(&mut database);
        demo_data::seed_contacts(&mut database);
        demo_data::seed_offline_demo_connection(&mut database);
        demo_data::seed_account_data(&mut database, today);
        // Valid by construction: a valid IBAN no account in Kontofux has.
        let _ = database.add_other_account(
            "Building Savings",
            demo_data::BUILDING_SAVINGS_IBAN,
            crate::reports::OtherAccountKind::Savings,
        );
        // Valid by construction (the demo tests check it).
        let seeded = demo_data::seed_depot(&mut database, today);
        debug_assert!(seeded.is_ok(), "{seeded:?}");
        let sent = demo_data::seed_sent_transfer(&mut database, today);
        debug_assert!(sent.is_ok(), "{sent:?}");
        // The demo entities come with fixed ids: count them as handed out,
        // or deleting the newest one would make its id available again.
        database.next_ids.account = next_free_id(0, database.accounts().map(|a| a.id));
        database.next_ids.group = next_free_id(0, database.account_groups.iter().map(|g| g.id));
        database.next_ids.transaction = next_free_id(0, database.transactions.iter().map(|tx| tx.id));
        database
    }

    /// A freshly created database for a real user: no accounts or
    /// transactions yet, but still pre-populated with the default
    /// [`Category`] tree — that's a genuinely useful template regardless
    /// of who's using the app, not demo data standing in for real content.
    pub fn empty() -> Self {
        let categories = default_categories();
        let next_ids =
            IdCounters { category: next_free_id(0, categories.iter().map(|c| c.id)), ..IdCounters::default() };
        Database { categories, next_ids, ..Database::default() }
    }

    pub(crate) fn accounts(&self) -> impl Iterator<Item = &Account> {
        self.account_groups.iter().flat_map(|group| &group.accounts)
    }

    /// Every account's current balance, summed within each currency (sorted
    /// by currency code). Never adds different currencies together — an
    /// account holding USD and one holding EUR produce two separate totals,
    /// not one meaningless sum.
    ///
    /// A depot counts with its valuation (see `crate::depot`), in the
    /// currency it is in; without one, with its balance.
    ///
    /// `account_ids` restricts this to the given accounts (e.g. every
    /// account in one group); `None` includes every account, for the "show
    /// everything" view.
    pub fn total_balances(&self, account_ids: Option<&[u64]>) -> Result<Vec<Money>, MoneyError> {
        let mut totals = CurrencyTotals::default();
        for account in self.accounts().filter(|account| matches_filter(account.id, account_ids)) {
            totals.add(self.current_value(account))?;
        }
        totals.into_money()
    }

    /// Finds the account with the given IBAN, if any. Comparison ignores
    /// whitespace and letter case, since humans and statement formats
    /// disagree on how to write an IBAN out (spaced in groups of four vs.
    /// the compact form every CAMT file actually uses).
    pub fn account_by_iban(&self, iban: &str) -> Option<&Account> {
        let target = normalize_iban(iban);
        self.accounts().find(|account| account.iban.as_deref().map(normalize_iban).as_ref() == Some(&target))
    }

    /// Mutable counterpart to [`Self::account_by_iban`], for updating an
    /// existing account (e.g. its balance) once a matching statement import
    /// has located it.
    pub fn account_by_iban_mut(&mut self, iban: &str) -> Option<&mut Account> {
        let target = normalize_iban(iban);
        self.account_groups
            .iter_mut()
            .flat_map(|group| &mut group.accounts)
            .find(|account| account.iban.as_deref().map(normalize_iban).as_ref() == Some(&target))
    }

    /// Adds a new account to the group named `group_name`, creating that
    /// group if it doesn't already exist. Groups are purely user-defined
    /// labels, so any name is accepted. The account's currency is that of
    /// `balance`. Returns the new account's id.
    pub fn add_account(&mut self, group_name: &str, name: String, account_type: AccountType, balance: Money) -> u64 {
        let id =
            allocate_id(&mut self.next_ids.account, self.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id));
        let account = Account {
            id,
            name,
            account_type,
            balance,
            available_balance: None,
            owner: None,
            iban: None,
            bic: None,
            account_number: None,
            bank_code: None,
            comment: None,
            balance_date: None,
            reference: ReferenceChoice::Unset,
            extras: BankExtras::default(),
            same_as: None,
        };

        self.put_into_group(group_name, account);
        id
    }

    /// Adds `account` to the group named `group_name`, creating it if
    /// needed.
    fn put_into_group(&mut self, group_name: &str, account: Account) {
        let id = match self.account_groups.iter().find(|group| group.name == group_name) {
            Some(group) => group.id,
            None => self.push_group(group_name.to_string()),
        };
        if let Some(group) = self.account_groups.iter_mut().find(|group| group.id == id) {
            group.accounts.push(account);
        }
    }

    /// Finds the account with the given id, wherever it is.
    pub fn account(&self, id: u64) -> Option<&Account> {
        self.accounts().find(|a| a.id == id)
    }

    /// Finds the account with the given id, wherever it is, for in-place
    /// editing (e.g. from an "Edit Account" dialog).
    pub fn account_mut(&mut self, id: u64) -> Option<&mut Account> {
        self.account_groups.iter_mut().flat_map(|group| &mut group.accounts).find(|a| a.id == id)
    }

    /// The reference account of the account `account_id`: where its money
    /// moves to and from by default (a depot's clearing account, a savings
    /// account's account to transfer to). `None` if it has none, or the
    /// stored one is no longer valid (see [`Self::set_reference_account`]).
    pub fn reference_account(&self, account_id: u64) -> Option<&Account> {
        let reference = self.account(account_id)?.reference_account_id()?;
        self.account(reference).filter(|account| is_valid_reference(account_id, account))
    }

    /// Sets (or with `None` clears) the reference account of the account
    /// `account_id`, of any type: any other account that isn't a
    /// securities account, of any bank connection or none. Clearing one
    /// the account had is remembered ([`Account::reference_unset`]): no
    /// bank setup or sync presets one again. Changes nothing on error.
    pub fn set_reference_account(
        &mut self,
        account_id: u64,
        reference: Option<u64>,
    ) -> Result<(), ReferenceAccountError> {
        self.account(account_id).ok_or(ReferenceAccountError::UnknownAccount)?;
        if let Some(reference) = reference {
            if !self.account(reference).is_some_and(|account| is_valid_reference(account_id, account)) {
                return Err(ReferenceAccountError::InvalidReference);
            }
        }
        if let Some(account) = self.account_mut(account_id) {
            account.reference = match (reference, account.reference) {
                (Some(id), _) => ReferenceChoice::Account(id),
                (None, ReferenceChoice::Unset) => ReferenceChoice::Unset,
                (None, ReferenceChoice::Cleared | ReferenceChoice::Account(_)) => ReferenceChoice::Cleared,
            };
        }
        // A depot's payments are matched on its reference account.
        self.match_depot_payments();
        Ok(())
    }

    /// The account `account_id` is a separate copy of (see
    /// [`Account::same_as_id`]): `None` if it is none, or the stored one is
    /// no longer valid (gone, itself, or a copy itself).
    pub fn original_of(&self, account_id: u64) -> Option<&Account> {
        let original = self.account(account_id)?.same_as?;
        self.account(original).filter(|account| account.id != account_id && account.same_as.is_none())
    }

    /// Records (or with `None` clears) that the account `account_id` is a
    /// separate copy of the account `original`: the same account at the
    /// bank, kept twice. Copies never chain: the original must be no copy,
    /// and the account no original of another. Changes nothing on error.
    pub fn set_same_as(&mut self, account_id: u64, original: Option<u64>) -> Result<(), SameAsError> {
        self.account(account_id).ok_or(SameAsError::UnknownAccount)?;
        if let Some(original) = original {
            let valid = original != account_id
                && self.account(original).is_some_and(|account| account.same_as.is_none())
                && !self.accounts().any(|account| account.same_as == Some(account_id));
            if !valid {
                return Err(SameAsError::InvalidOriginal);
            }
        }
        if let Some(account) = self.account_mut(account_id) {
            account.same_as = original;
        }
        Ok(())
    }

    /// The account `account_id` stands for at the bank: its original if it
    /// is a separate copy (see [`Self::original_of`]), else itself. Own-IBAN
    /// checks and transfers between accounts name this one.
    pub fn bank_account_of(&self, account_id: u64) -> u64 {
        self.original_of(account_id).map_or(account_id, |original| original.id)
    }

    /// The accounts that are the same account at the bank as `account_id`
    /// (its original and every copy of that, see [`Self::original_of`]),
    /// itself included, in id order; empty for an unknown account.
    pub fn twins_of(&self, account_id: u64) -> Vec<u64> {
        if self.account(account_id).is_none() {
            return Vec::new();
        }
        let original = self.bank_account_of(account_id);
        let mut twins: Vec<u64> = self
            .accounts()
            .filter(|account| account.id == original || self.bank_account_of(account.id) == original)
            .map(|account| account.id)
            .collect();
        twins.sort_unstable();
        twins
    }

    /// Every valid separate copy (see [`Self::original_of`]) with its
    /// original: for checks that look at many accounts at once.
    pub fn originals_of_copies(&self) -> std::collections::HashMap<u64, u64> {
        self.accounts().filter_map(|account| Some((account.id, self.original_of(account.id)?.id))).collect()
    }

    /// The accounts whose stored [`Account::same_as_id`] is not valid (see
    /// [`Self::original_of`]): gone, themselves, or a copy themselves.
    pub(crate) fn invalid_same_as(&self) -> Vec<u64> {
        self.accounts()
            .filter(|account| account.same_as.is_some() && self.original_of(account.id).is_none())
            .map(|account| account.id)
            .collect()
    }

    /// Clears every stored [`Account::same_as_id`] that isn't valid, all
    /// judged before any is cleared, so the result doesn't depend on the
    /// accounts' order (a cycle loses both links); returns how many. The
    /// app never stores one, but a file made by hand or by another program
    /// may hold a chain or a cycle.
    pub(crate) fn clear_invalid_same_as(&mut self) -> usize {
        let invalid = self.invalid_same_as();
        for id in &invalid {
            if let Some(account) = self.account_mut(*id) {
                account.same_as = None;
            }
        }
        invalid.len()
    }

    /// Finds the group with the given id.
    pub fn group(&self, id: u64) -> Option<&AccountGroup> {
        self.account_groups.iter().find(|group| group.id == id)
    }

    /// The group the account `account_id` is in.
    pub fn group_of(&self, account_id: u64) -> Option<&AccountGroup> {
        self.account_groups.iter().find(|group| group.accounts.iter().any(|account| account.id == account_id))
    }

    /// Adds an empty group named `name` (trimmed) after the others and
    /// returns its id. Names stay unique, as in [`Self::rename_group`].
    /// Changes nothing on error.
    pub fn add_group(&mut self, name: &str) -> Result<u64, GroupNameError> {
        let name = self.check_group_name(name, None)?.to_string();
        Ok(self.push_group(name))
    }

    /// Adds an empty group named `name` after the others; returns its id.
    fn push_group(&mut self, name: String) -> u64 {
        let id = allocate_id(&mut self.next_ids.group, self.account_groups.iter().map(|g| g.id));
        self.account_groups.push(AccountGroup { id, name, accounts: Vec::new(), show_total: false });
        id
    }

    /// `name` trimmed, if the group `id` (`None`: a new one) may have it.
    fn check_group_name<'a>(&self, name: &'a str, id: Option<u64>) -> Result<&'a str, GroupNameError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(GroupNameError::Empty);
        }
        if self.account_groups.iter().any(|group| Some(group.id) != id && group.name == name) {
            return Err(GroupNameError::Taken);
        }
        Ok(name)
    }

    /// Renames the group with the given id to `new_name` (trimmed). Group
    /// names stay unique, because [`Self::add_account`] and
    /// [`Self::move_account_to_group`] choose the group by name: a name
    /// another group has is refused. Changes nothing on error.
    pub fn rename_group(&mut self, id: u64, new_name: &str) -> Result<(), GroupNameError> {
        if self.group(id).is_none() {
            return Err(GroupNameError::UnknownGroup);
        }
        let name = self.check_group_name(new_name, Some(id))?;
        if let Some(group) = self.account_groups.iter_mut().find(|g| g.id == id) {
            group.name = name.to_string();
        }
        Ok(())
    }

    /// Sets whether the account list shows the total of the group's
    /// accounts. Returns whether a group with that id was found.
    pub fn set_group_show_total(&mut self, id: u64, show_total: bool) -> bool {
        match self.account_groups.iter_mut().find(|group| group.id == id) {
            Some(group) => {
                group.show_total = show_total;
                true
            }
            None => false,
        }
    }

    /// Removes the group with the given id, which must have no accounts;
    /// its own report period goes with it. Changes nothing on error.
    pub fn remove_empty_group(&mut self, id: u64) -> Result<(), ArrangeError> {
        let group = self.group(id).ok_or(ArrangeError::UnknownGroup)?;
        if !group.accounts.is_empty() {
            return Err(ArrangeError::GroupNotEmpty);
        }
        self.account_groups.retain(|group| group.id != id);
        self.prune_scope_periods();
        Ok(())
    }

    /// Places the account `account_id` in the group `group_id`, before the
    /// account `before` of that group or, with `None`, after its last one.
    /// The group it leaves stays, even without accounts. Returns whether
    /// that changed anything; changes nothing on error.
    pub fn place_account(&mut self, account_id: u64, group_id: u64, before: Option<u64>) -> Result<bool, ArrangeError> {
        let position = |account_groups: &[AccountGroup], group: usize, id: u64| {
            account_groups[group].accounts.iter().position(|account| account.id == id)
        };
        let (from, old_index) = (0..self.account_groups.len())
            .find_map(|group| Some((group, position(&self.account_groups, group, account_id)?)))
            .ok_or(ArrangeError::UnknownAccount)?;
        let to = self.account_groups.iter().position(|group| group.id == group_id).ok_or(ArrangeError::UnknownGroup)?;
        if before.is_some_and(|before| position(&self.account_groups, to, before).is_none()) {
            return Err(ArrangeError::UnknownPlace);
        }
        if before == Some(account_id) {
            return Ok(false);
        }
        let account = self.account_groups[from].accounts.remove(old_index);
        let index = before
            .and_then(|before| position(&self.account_groups, to, before))
            .unwrap_or(self.account_groups[to].accounts.len());
        self.account_groups[to].accounts.insert(index, account);
        Ok(from != to || index != old_index)
    }

    /// Places the group `group_id` with its accounts before the group
    /// `before` or, with `None`, after the last one. Returns whether that
    /// changed anything; changes nothing on error.
    pub fn place_group(&mut self, group_id: u64, before: Option<u64>) -> Result<bool, ArrangeError> {
        let position =
            |account_groups: &[AccountGroup], id: u64| account_groups.iter().position(|group| group.id == id);
        let old_index = position(&self.account_groups, group_id).ok_or(ArrangeError::UnknownGroup)?;
        if before.is_some_and(|before| position(&self.account_groups, before).is_none()) {
            return Err(ArrangeError::UnknownPlace);
        }
        if before == Some(group_id) {
            return Ok(false);
        }
        let group = self.account_groups.remove(old_index);
        let index =
            before.and_then(|before| position(&self.account_groups, before)).unwrap_or(self.account_groups.len());
        self.account_groups.insert(index, group);
        Ok(index != old_index)
    }

    /// Moves the account with `account_id` into the group named
    /// `group_name`, after its last account, creating that group if it
    /// doesn't already exist (as [`Self::add_account`] does). Its old group
    /// stays, even without accounts. A no-op, not an error, if the account
    /// is already in that group.
    ///
    /// Returns whether an account with that id was found.
    pub fn move_account_to_group(&mut self, account_id: u64, group_name: &str) -> bool {
        if self.account(account_id).is_none() {
            return false;
        }
        let group_id = match self.account_groups.iter().find(|group| group.name == group_name) {
            Some(group) if group.accounts.iter().any(|account| account.id == account_id) => return true,
            Some(group) => group.id,
            None => self.push_group(group_name.to_string()),
        };
        self.place_account(account_id, group_id, None).is_ok()
    }

    /// Removes the account with the given id, wherever it is. Its group
    /// stays, even without accounts.
    ///
    /// Its bank account link, if any, goes with it, and so do rules that
    /// only apply to it, and a depot's securities data (see
    /// `crate::depot`). Accounts that had it as reference account lose it.
    ///
    /// Returns whether an account with that id was found and removed.
    pub fn remove_account(&mut self, id: u64) -> bool {
        if self.account(id).is_none() {
            return false;
        }
        for group in &mut self.account_groups {
            group.accounts.retain(|account| account.id != id);
        }
        self.account_links.retain(|link| link.account_id != id);
        let removed: HashSet<u64> = self.transactions.iter().filter(|tx| tx.account_id == id).map(|tx| tx.id).collect();
        self.transactions.retain(|tx| tx.account_id != id);
        // Ids are not reused (`IdCounters`), but nothing may keep pointing
        // at an account that no longer exists.
        for tx in self.transactions.filter_mut(|tx| tx.provenance.origin_account_id == Some(id)) {
            tx.provenance.origin_account_id = None;
        }
        // Their blobs become garbage, removed after the next unlock.
        self.attachments.retain(|attachment| {
            attachment.account_id != Some(id) && attachment.transaction_id.is_none_or(|tx| !removed.contains(&tx))
        });
        self.remove_payment_orders_of(id);
        self.dismissed_bookings.retain(|dismissed| dismissed.account_id != id);
        self.statement_records.retain(|record| record.account_id != id);
        self.remove_depot_data_of(id, &removed);
        for account in self.account_groups.iter_mut().flat_map(|group| &mut group.accounts) {
            if account.reference_account_id() == Some(id) {
                account.reference = ReferenceChoice::Unset;
            }
            if account.same_as == Some(id) {
                account.same_as = None;
            }
        }
        self.forget_account_in_imports(id);
        // A rule only for this account can never apply again.
        self.category_rules.retain(|rule| !rule.conditions.contains(&RuleCondition::Account(id)));
        self.prune_scope_periods();
        self.match_depot_payments();
        true
    }

    /// What [`Self::remove_account`] would remove besides the account
    /// itself; `None` for an unknown account.
    pub fn account_deletion(&self, id: u64) -> Option<AccountDeletion> {
        self.account(id)?;
        let removed: HashSet<u64> = self.transactions.iter().filter(|tx| tx.account_id == id).map(|tx| tx.id).collect();
        Some(AccountDeletion {
            transactions: removed.len(),
            documents: self
                .attachments
                .iter()
                .filter(|a| a.account_id == Some(id) || a.transaction_id.is_some_and(|tx| removed.contains(&tx)))
                .count(),
            linked: self.account_links.iter().any(|link| link.account_id == id),
            payment_orders: self.payment_orders.iter().filter(|order| order.account_id() == id).count(),
            security_entries: self.security_entries(id).count(),
            depot_snapshots: self.depot_snapshots.iter().filter(|snapshot| snapshot.account_id == id).count(),
        })
    }

    /// How many deleted bank and file bookings are remembered per account
    /// (see [`Self::remove_transaction`]); accounts without any are left
    /// out.
    pub fn dismissed_booking_counts(&self) -> std::collections::HashMap<u64, usize> {
        let mut counts = std::collections::HashMap::new();
        for dismissed in &self.dismissed_bookings {
            *counts.entry(dismissed.account_id).or_insert(0) += 1;
        }
        counts
    }

    /// Forgets the deleted bookings remembered for `account_id`, so the
    /// next sync or import may bring them back. Returns how many there
    /// were.
    pub fn forget_dismissed_bookings(&mut self, account_id: u64) -> usize {
        let before = self.dismissed_bookings.len();
        self.dismissed_bookings.retain(|dismissed| dismissed.account_id != account_id);
        before - self.dismissed_bookings.len()
    }

    /// What the Overview shows of the given accounts at once: the
    /// [`Self::total_balances`] and the [`Self::balance_history`] by
    /// `period`. Each figure fails on its own, as the separate functions
    /// do. (Income, spending and the change of the balance come from the
    /// report analysis, as in the Reports tab.)
    pub fn overview_figures(&self, account_ids: Option<&[u64]>, period: BalancePeriod) -> OverviewFigures {
        let scope = BalanceScope::of(self, account_ids);
        let mut sums = PeriodSums::new(period);
        for tx in self.transactions.iter().filter(|tx| matches_filter(tx.account_id, account_ids)) {
            if !scope.depots.contains(&tx.account_id) {
                sums.add(tx);
            }
        }
        OverviewFigures {
            totals: self.total_balances(account_ids),
            history: sums.finish().and_then(|sums| self.history_from(&scope, &sums, period)),
        }
    }

    /// One data point per (currency, period) pair for *every* period
    /// between the currency's earliest and latest data at the given
    /// granularity — including periods without any, whose balance is
    /// simply carried over unchanged from the period before, so a chart
    /// plotting this renders a flat line across any gap rather than
    /// skipping straight over it. Currencies are never mixed: each
    /// currency's series is computed independently. At most the newest
    /// [`MAX_BALANCE_POINTS`] periods per currency.
    ///
    /// Cash accounts store only their current balance and individual
    /// transactions, so their history is reconstructed backwards from the
    /// current total: the most recent period's end-balance is the current
    /// balance, and each earlier period's end-balance is the next period's
    /// end-balance minus that next period's booked transactions (zero, for a
    /// period with none). Pending ones aren't in the balance, so they don't
    /// count (as in `reports::change`).
    ///
    /// Depots (see `crate::depot`) have no transactions but snapshots of
    /// their holdings: each period adds the total of the newest snapshot on
    /// or before its end. Before a depot's first snapshot with a total it
    /// adds nothing; history is never invented for it.
    ///
    /// `account_ids` restricts this to the given accounts (`None`: all).
    pub fn balance_history(
        &self,
        account_ids: Option<&[u64]>,
        period: BalancePeriod,
    ) -> Result<Vec<BalancePoint>, MoneyError> {
        let scope = BalanceScope::of(self, account_ids);
        let mut sums = PeriodSums::new(period);
        for tx in self
            .transactions
            .iter()
            .filter(|tx| matches_filter(tx.account_id, account_ids) && !scope.depots.contains(&tx.account_id))
        {
            sums.add(tx);
        }
        self.history_from(&scope, &sums.finish()?, period)
    }

    /// [`Self::balance_history`] of `scope`, given the sums of its cash
    /// accounts' transactions per currency and period.
    fn history_from(
        &self,
        scope: &BalanceScope<'_>,
        sums_by_currency: &BTreeMap<Currency, BTreeMap<i64, i128>>,
        period: BalancePeriod,
    ) -> Result<Vec<BalancePoint>, MoneyError> {
        let mut cash_totals = CurrencyTotals::default();
        for account in scope.accounts.iter().filter(|account| !scope.depots.contains(&account.id)) {
            cash_totals.add(account.balance)?;
        }
        // Per currency, each depot's (period, total) in date order.
        let mut depot_series: BTreeMap<Currency, Vec<Vec<(i64, i128)>>> = BTreeMap::new();
        for &depot in &scope.depots {
            let mut by_currency: BTreeMap<Currency, Vec<(i64, i128)>> = BTreeMap::new();
            for snapshot in self.depot_snapshots(depot) {
                if let Some(total) = snapshot.total {
                    let point = (period_key(snapshot.as_of, period), i128::from(total.minor()));
                    by_currency.entry(total.currency()).or_default().push(point);
                }
            }
            for (currency, series) in by_currency {
                depot_series.entry(currency).or_default().push(series);
            }
        }

        let currencies: std::collections::BTreeSet<Currency> =
            sums_by_currency.keys().chain(depot_series.keys()).copied().collect();
        let mut result = Vec::new();
        for currency in currencies {
            let no_sums = BTreeMap::new();
            let period_sums = sums_by_currency.get(&currency).unwrap_or(&no_sums);
            let depots = depot_series.get(&currency).map(Vec::as_slice).unwrap_or_default();
            let keys =
                period_sums.keys().copied().chain(depots.iter().flat_map(|series| series.iter().map(|(key, _)| *key)));
            let (Some(min_key), Some(max_key)) = (keys.clone().min(), keys.max()) else {
                continue;
            };

            // Only the newest periods: one absurd date (e.g. year 999999)
            // must not make this allocate and draw millions of points.
            let first_key = min_key.max(max_key.saturating_sub(MAX_BALANCE_POINTS as i64 - 1));
            let len = usize::try_from(max_key - first_key + 1).unwrap_or(0);
            let mut balances = Vec::with_capacity(len);
            let mut running = cash_totals.get(currency);
            for key in (first_key..=max_key).rev() {
                balances.push(running);
                let period_sum = period_sums.get(&key).copied().unwrap_or(0);
                running = running.checked_sub(period_sum).ok_or(MoneyError::Overflow)?;
            }
            balances.reverse();
            for series in depots {
                let mut points = series.iter().peekable();
                let mut value = None;
                for (key, balance) in (first_key..=max_key).zip(&mut balances) {
                    while let Some((_, total)) = points.next_if(|(snapshot_key, _)| *snapshot_key <= key) {
                        value = Some(*total);
                    }
                    if let Some(value) = value {
                        *balance = balance.checked_add(value).ok_or(MoneyError::Overflow)?;
                    }
                }
            }
            for (key, balance) in (first_key..=max_key).zip(balances) {
                result.push(BalancePoint {
                    period_start: period_start(key, period),
                    balance: Money::from_minor_i128(balance, currency)?,
                });
            }
        }
        Ok(result)
    }

    /// The transactions of the given accounts (`None`: all), newest booking
    /// date first; entries of the same day keep their stored order. Shares
    /// instead of cloning, so building a view of a long history costs no
    /// copies of the transactions.
    pub fn transactions_newest_first(&self, account_ids: Option<&[u64]>) -> Vec<&Arc<Transaction>> {
        let mut transactions: Vec<&Arc<Transaction>> =
            self.transactions.iter_shared().filter(|tx| matches_filter(tx.account_id, account_ids)).collect();
        transactions.sort_by_key(|tx| std::cmp::Reverse(tx.booking_date));
        transactions
    }

    /// Finds the transaction with the given id.
    pub fn transaction(&self, id: u64) -> Option<&Transaction> {
        self.transactions.iter().find(|tx| tx.id == id)
    }

    /// The transactions whose ids are in `ids`, in stored order; unknown ids
    /// are skipped. One pass over the transactions (ending once all are
    /// found), where looking each id up with [`Self::transaction`] would
    /// pass over them once per id.
    pub fn transactions_with_ids<'a, S: BuildHasher>(
        &'a self,
        ids: &'a HashSet<u64, S>,
    ) -> impl Iterator<Item = &'a Transaction> + 'a {
        // Ids are unique: once `ids.len()` are found, no other can match.
        self.transactions.iter().filter(move |tx| ids.contains(&tx.id)).take(ids.len())
    }

    /// Finds the transaction with the given id, for in-place editing (e.g.
    /// from an "Edit Transaction" dialog).
    pub fn transaction_mut(&mut self, id: u64) -> Option<&mut Transaction> {
        self.transactions.by_id_mut(id)
    }

    /// Adds a manually-entered `transaction` to `account_id`, assigning it
    /// a fresh id and adjusting the account's balance by its amount.
    ///
    /// Which transactions move the stored balance (here, in
    /// [`Self::update_transaction`] and in [`Self::remove_transaction`]):
    /// only booked, manually entered ones in the account's own currency.
    /// The balance is the *booked* balance, so pending entries never move
    /// it. A booking from a bank sync or statement file is already part of
    /// the balance the bank or statement reported (or, without one, never
    /// moved it when it was merged), so editing or deleting it — e.g. a
    /// duplicate the user removes — leaves the bank-reported balance alone
    /// until the next sync or import replaces it anyway. A foreign-currency
    /// amount can't be converted without an exchange rate, so it is
    /// recorded but leaves the balance unchanged.
    ///
    /// Returns the new transaction's id, or an error (and changes nothing)
    /// if the balance would overflow.
    pub fn add_transaction(&mut self, account_id: u64, mut transaction: Transaction) -> Result<u64, MoneyError> {
        let mut staged = Vec::new();
        if moves_balance(&transaction) {
            self.stage_balance_change(&mut staged, account_id, transaction.amount, BalanceEffect::Add)?;
        }

        let id = self.next_transaction_id();
        self.mark_transaction_ids_used(id);
        transaction.id = id;
        transaction.account_id = account_id;
        self.transactions.push(transaction);
        self.commit_balances(staged);
        self.match_depot_payments();
        Ok(id)
    }

    /// Replaces the transaction with `id` with `transaction`, moving it to
    /// `account_id` if that differs from its current account. Whichever
    /// account(s) actually held it before and after are adjusted by
    /// exactly the balance change this edit causes: the old amount is
    /// backed out of the old account and the new amount added to the new
    /// one — the same account, for a plain edit that doesn't move it
    /// between accounts. Only transactions that move the balance count,
    /// see [`Self::add_transaction`].
    ///
    /// Returns whether a transaction with that id was found, or an error
    /// (and changes nothing) if a balance would overflow.
    pub fn update_transaction(
        &mut self,
        id: u64,
        account_id: u64,
        mut transaction: Transaction,
    ) -> Result<bool, MoneyError> {
        let Some(index) = self.transactions.iter().position(|tx| tx.id == id) else {
            return Ok(false);
        };
        let old = &self.transactions[index];

        let mut staged = Vec::new();
        if moves_balance(old) {
            self.stage_balance_change(&mut staged, old.account_id, old.amount, BalanceEffect::Remove)?;
        }
        if moves_balance(&transaction) {
            self.stage_balance_change(&mut staged, account_id, transaction.amount, BalanceEffect::Add)?;
        }

        transaction.id = id;
        transaction.account_id = account_id;
        // A transaction an import brought in stays its import's, and is the
        // user's work once changed: removing the import keeps it.
        transaction.provenance.import_batch.clone_from(&old.provenance.import_batch);
        if transaction != **old {
            if let Some(imported) = &mut transaction.provenance.import_batch {
                imported.edited = true;
            }
            // The user looked at it and changed it: it is theirs to judge,
            // no longer a possible duplicate to point out.
            forget_possible_duplicate(&mut transaction);
        }
        self.transactions.replace(index, transaction);
        self.commit_balances(staged);
        self.match_depot_payments();
        Ok(true)
    }

    /// Removes the transaction with the given id, backing its amount back
    /// out of its account's balance if it moved it (see
    /// [`Self::add_transaction`]); its attachments go with it (their blobs
    /// become garbage). A booking from a bank sync or statement file is
    /// remembered as dismissed, so the next overlapping sync or re-import
    /// doesn't bring it back (see `crate::sync`). Returns whether a
    /// transaction with that id was found and removed, or an error (and
    /// changes nothing) if the balance would overflow.
    pub fn remove_transaction(&mut self, id: u64) -> Result<bool, MoneyError> {
        let Some(index) = self.transactions.iter().position(|tx| tx.id == id) else {
            return Ok(false);
        };
        let removed = &self.transactions[index];
        let mut staged = Vec::new();
        if moves_balance(removed) {
            self.stage_balance_change(&mut staged, removed.account_id, removed.amount, BalanceEffect::Remove)?;
        }

        let removed = self.transactions.remove(index);
        self.dismiss(&removed);
        self.commit_balances(staged);
        self.unmatch_payment_orders(|matched| matched == id);
        self.unlink_depot_payments(|linked| linked == id);
        self.attachments.retain(|attachment| attachment.transaction_id != Some(id));
        self.match_depot_payments();
        Ok(true)
    }

    /// Marks the transactions with `ids` as reviewed or not (a batch edit
    /// of the Transactions tab, or one row's mark). Unknown ids are ignored.
    /// Marking one reviewed confirms it: it is no longer a possible
    /// duplicate (`keys::POSSIBLE_DUPLICATE`). Returns how many
    /// transactions changed.
    pub fn set_transactions_reviewed(&mut self, ids: &HashSet<u64>, reviewed: bool) -> usize {
        let mut changed = 0;
        for tx in self.transactions.filter_mut(|tx| ids.contains(&tx.id) && tx.checkmark != reviewed) {
            tx.checkmark = reviewed;
            if reviewed {
                forget_possible_duplicate(tx);
            }
            changed += 1;
        }
        changed
    }

    /// Whether [`Self::set_transactions_reviewed`] with the same arguments
    /// would change anything, so that a batch edit that wouldn't can be
    /// skipped without touching (or copying) the database.
    pub fn would_change_reviewed(&self, ids: &HashSet<u64>, reviewed: bool) -> bool {
        self.transactions.iter().any(|tx| ids.contains(&tx.id) && tx.checkmark != reviewed)
    }

    /// Removes the transactions with `ids` at once, each the way
    /// [`Self::remove_transaction`] does (balances, remembered deletions,
    /// payment orders, attachments), in one pass over the history rather
    /// than one per id. All or nothing: if a balance would overflow, an
    /// error is returned and nothing changes. Unknown ids are ignored.
    /// Returns how many transactions were removed.
    pub fn remove_transactions(&mut self, ids: &HashSet<u64>) -> Result<usize, MoneyError> {
        self.remove_transactions_remembering(ids, true)
    }

    /// [`Self::remove_transactions`]; the bookings among them are
    /// remembered as deleted only if `remember`.
    pub(crate) fn remove_transactions_remembering(
        &mut self,
        ids: &HashSet<u64>,
        remember: bool,
    ) -> Result<usize, MoneyError> {
        let mut staged = Vec::new();
        for tx in self.transactions.iter().filter(|tx| ids.contains(&tx.id) && moves_balance(tx)) {
            self.stage_balance_change(&mut staged, tx.account_id, tx.amount, BalanceEffect::Remove)?;
        }
        let removed = self.transactions.extract(|tx| ids.contains(&tx.id));
        for tx in removed.iter().filter(|_| remember) {
            self.dismiss(tx);
        }
        self.commit_balances(staged);
        let removed_ids: HashSet<u64> = removed.iter().map(|tx| tx.id).collect();
        self.unmatch_payment_orders(|id| removed_ids.contains(&id));
        self.unlink_depot_payments(|id| removed_ids.contains(&id));
        self.attachments.retain(|attachment| attachment.transaction_id.is_none_or(|id| !removed_ids.contains(&id)));
        self.match_depot_payments();
        Ok(removed.len())
    }

    /// Computes (without applying) `account_id`'s balance after `effect`
    /// of `amount`, on top of any change already in `staged`. Nothing is
    /// staged for unknown accounts or foreign-currency amounts.
    fn stage_balance_change(
        &self,
        staged: &mut Vec<(u64, Money)>,
        account_id: u64,
        amount: Money,
        effect: BalanceEffect,
    ) -> Result<(), MoneyError> {
        let current = match staged.iter().find(|(id, _)| *id == account_id) {
            Some((_, balance)) => *balance,
            None => match self.account(account_id) {
                Some(account) => account.balance,
                None => return Ok(()),
            },
        };
        if current.currency() != amount.currency() {
            return Ok(());
        }
        let updated = match effect {
            BalanceEffect::Add => current.checked_add(amount)?,
            BalanceEffect::Remove => current.checked_sub(amount)?,
        };
        match staged.iter_mut().find(|(id, _)| *id == account_id) {
            Some(entry) => entry.1 = updated,
            None => staged.push((account_id, updated)),
        }
        Ok(())
    }

    fn commit_balances(&mut self, staged: Vec<(u64, Money)>) {
        for (account_id, balance) in staged {
            if let Some(account) = self.account_mut(account_id) {
                account.balance = balance;
            }
        }
    }

    /// The stored state of `backend` for `login`, if it has saved any.
    pub fn backend_state(&self, backend: &BackendId, login: &str) -> Option<&BackendState> {
        self.backend_states.iter().find(|state| state.backend == *backend && state.login == login)
    }

    /// Stores `state`, replacing any earlier state of the same backend and
    /// login.
    pub fn set_backend_state(&mut self, state: BackendState) {
        let same = |existing: &&mut BackendState| existing.backend == state.backend && existing.login == state.login;
        match self.backend_states.iter_mut().find(same) {
            Some(existing) => *existing = state,
            None => self.backend_states.push(state),
        }
    }

    /// Removes the state of `backend` for `login`; whether there was one.
    pub fn remove_backend_state(&mut self, backend: &BackendId, login: &str) -> bool {
        let before = self.backend_states.len();
        self.backend_states.retain(|state| state.backend != *backend || state.login != login);
        self.backend_states.len() != before
    }

    /// The id the next new transaction gets; see
    /// [`Self::mark_transaction_ids_used`].
    pub(crate) fn next_transaction_id(&self) -> u64 {
        next_free_id(self.next_ids.transaction, self.transactions.iter().map(|tx| tx.id))
    }

    /// Records that every transaction id up to and including `last` has
    /// been handed out.
    pub(crate) fn mark_transaction_ids_used(&mut self, last: u64) {
        self.next_ids.transaction = self.next_ids.transaction.max(last.saturating_add(1));
    }
}

/// Whether `tx` moves its account's stored balance; see
/// [`Database::add_transaction`].
fn moves_balance(tx: &Transaction) -> bool {
    tx.status.is_booked() && tx.provenance.source == TransactionSource::Manual
}

/// What the Overview shows of some accounts; see
/// [`Database::overview_figures`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewFigures {
    /// See [`Database::total_balances`].
    pub totals: Result<Vec<Money>, MoneyError>,
    /// See [`Database::balance_history`].
    pub history: Result<Vec<BalancePoint>, MoneyError>,
}

/// The accounts a balance history covers, and which of them are depots
/// (valued by their snapshots, not their transactions).
struct BalanceScope<'a> {
    accounts: Vec<&'a Account>,
    depots: HashSet<u64>,
}

impl<'a> BalanceScope<'a> {
    fn of(database: &'a Database, account_ids: Option<&[u64]>) -> Self {
        let accounts: Vec<&Account> =
            database.accounts().filter(|account| matches_filter(account.id, account_ids)).collect();
        let depots = accounts
            .iter()
            .filter(|account| account.account_type == AccountType::Depot)
            .map(|account| account.id)
            .collect();
        BalanceScope { accounts, depots }
    }
}

/// The sums of the booked transactions per currency and `period` bucket (see
/// [`period_key`]), for a balance history: an account's balance is the
/// booked one, so what the bank only announced was never part of it.
struct PeriodSums {
    period: BalancePeriod,
    /// `None` once a sum overflowed.
    sums: Option<BTreeMap<Currency, BTreeMap<i64, i128>>>,
}

impl PeriodSums {
    fn new(period: BalancePeriod) -> Self {
        PeriodSums { period, sums: Some(BTreeMap::new()) }
    }

    fn add(&mut self, tx: &Transaction) {
        if !tx.status.is_booked() {
            return;
        }
        let Some(sums) = &mut self.sums else { return };
        let sum =
            sums.entry(tx.amount.currency()).or_default().entry(period_key(tx.booking_date, self.period)).or_insert(0);
        match sum.checked_add(i128::from(tx.amount.minor())) {
            Some(new) => *sum = new,
            None => self.sums = None,
        }
    }

    fn finish(self) -> Result<BTreeMap<Currency, BTreeMap<i64, i128>>, MoneyError> {
        self.sums.ok_or(MoneyError::Overflow)
    }
}

/// Whether `account_id` passes an optional account-id filter: every id
/// passes `None` (the "show everything" case), otherwise only ids present
/// in the given slice do.
fn matches_filter(account_id: u64, account_ids: Option<&[u64]>) -> bool {
    account_ids.is_none_or(|ids| ids.contains(&account_id))
}

/// A sortable integer identifying which `period`-sized bucket `date` falls
/// into — two dates in the same bucket always produce the same key, and
/// keys sort in the same chronological order as the dates themselves.
/// Paired with [`period_start`], which turns a key back into the date that
/// bucket starts on.
pub(crate) fn period_key(date: Date, period: BalancePeriod) -> i64 {
    match period {
        BalancePeriod::Day => date.day_number(),
        BalancePeriod::Week => (date.week_start().day_number() - FIRST_MONDAY).div_euclid(7),
        BalancePeriod::Month => i64::from(date.year()) * 12 + i64::from(date.month()) - 1,
        BalancePeriod::Quarter => i64::from(date.year()) * 4 + (i64::from(date.month()) - 1) / 3,
        BalancePeriod::Year => i64::from(date.year()),
    }
}

/// Day number of 1970-01-05, a Monday: weeks are counted from there, so
/// consecutive weeks have consecutive keys.
const FIRST_MONDAY: i64 = 4;

/// Inverse of [`period_key`]: the first date covered by the bucket `key`
/// identifies. Keys come from valid dates, so the date always exists; the
/// fallback only keeps this total.
pub(crate) fn period_start(key: i64, period: BalancePeriod) -> Date {
    let first_of = |year: i64, month: i64| {
        i32::try_from(year).ok().and_then(|year| Date::new(year, month as u32, 1)).unwrap_or(Date::MIN)
    };
    match period {
        BalancePeriod::Day => Date::from_day_number(key),
        BalancePeriod::Week => Date::from_day_number(key.saturating_mul(7).saturating_add(FIRST_MONDAY)),
        BalancePeriod::Month => first_of(key.div_euclid(12), key.rem_euclid(12) + 1),
        BalancePeriod::Quarter => first_of(key.div_euclid(4), key.rem_euclid(4) * 3 + 1),
        BalancePeriod::Year => first_of(key, 1),
    }
}

/// Whether `candidate` may be the reference account of the account
/// `account_id`: another account that isn't a securities account.
fn is_valid_reference(account_id: u64, candidate: &Account) -> bool {
    candidate.id != account_id && candidate.account_type != AccountType::Depot
}

/// Takes the mark of a possible duplicate (`keys::POSSIBLE_DUPLICATE`) off
/// `tx`, once the user confirmed or changed it.
fn forget_possible_duplicate(tx: &mut Transaction) {
    use kontofux_model::extras::keys;
    if tx.extras.has(keys::POSSIBLE_DUPLICATE) {
        let mut extras = tx.extras.edit();
        extras.remove(keys::POSSIBLE_DUPLICATE.number());
        tx.extras = extras.build();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{PeriodMode, PeriodOwner};
    use crate::test_util::DEMO_DAY;
    use crate::{AttachmentKind, BlobId, BookingStatus, Timestamp};

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn usd(minor: i64) -> Money {
        Money::from_minor(minor, Currency::new("USD").unwrap())
    }

    fn tx(amount: Money, (year, month, day): (i32, u32, u32)) -> Transaction {
        Transaction { amount, booking_date: Date::new(year, month, day).unwrap(), ..Transaction::default() }
    }

    fn named_tx(counterparty: &str, amount: Money, date: (i32, u32, u32)) -> Transaction {
        Transaction { counterparty: counterparty.to_string(), ..tx(amount, date) }
    }

    /// Three cash accounts, 1 to 3.
    fn three_accounts() -> Database {
        let mut database = Database::default();
        for name in ["A", "B", "C"] {
            database.add_account("Group", name.to_string(), AccountType::Cash, eur(0));
        }
        database
    }

    #[test]
    fn an_account_is_recorded_as_a_copy_of_another() {
        let mut database = three_accounts();
        assert_eq!(database.original_of(2), None);
        database.set_same_as(2, Some(1)).unwrap();
        assert_eq!(database.original_of(2).map(|account| account.id), Some(1));
        assert_eq!(database.original_of(1), None, "the original is no copy");
        database.set_same_as(3, Some(1)).unwrap();
        assert_eq!(database.original_of(3).map(|account| account.id), Some(1), "an original may have copies");
        database.set_same_as(2, None).unwrap();
        assert_eq!(database.original_of(2), None);
        assert_eq!(database.account(2).unwrap().same_as_id(), None);
    }

    /// Copies never chain or circle, so "the original" is always one step.
    #[test]
    fn copies_of_copies_and_of_itself_are_refused() {
        let mut database = three_accounts();
        database.set_same_as(2, Some(1)).unwrap();
        let before = database.clone();
        assert_eq!(database.set_same_as(3, Some(2)), Err(SameAsError::InvalidOriginal), "a copy of a copy");
        assert_eq!(database.set_same_as(1, Some(3)), Err(SameAsError::InvalidOriginal), "an original as a copy");
        assert_eq!(database.set_same_as(1, Some(2)), Err(SameAsError::InvalidOriginal), "a cycle");
        assert_eq!(database.set_same_as(3, Some(3)), Err(SameAsError::InvalidOriginal), "itself");
        assert_eq!(database.set_same_as(3, Some(99)), Err(SameAsError::InvalidOriginal), "no such original");
        assert_eq!(database.set_same_as(99, Some(1)), Err(SameAsError::UnknownAccount));
        assert_eq!(database.set_same_as(99, None), Err(SameAsError::UnknownAccount));
        assert_eq!(database, before, "nothing changed");
        database.set_same_as(2, Some(3)).unwrap();
        assert_eq!(database.original_of(2).map(|account| account.id), Some(3), "a copy may change its original");
    }

    #[test]
    fn twins_are_an_original_and_its_copies() {
        let mut database = Database::default();
        for name in ["Giro", "Giro copy", "Other", "Giro second copy"] {
            database.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR));
        }
        database.set_same_as(2, Some(1)).unwrap();
        database.set_same_as(4, Some(1)).unwrap();

        assert_eq!(database.twins_of(1), [1, 2, 4]);
        assert_eq!(database.twins_of(2), [1, 2, 4], "a copy finds its original and the other copies");
        assert_eq!(database.twins_of(3), [3], "an account without copies is alone");
        assert!(database.twins_of(99).is_empty());
        assert_eq!((database.bank_account_of(2), database.bank_account_of(1), database.bank_account_of(3)), (1, 1, 3));
        assert_eq!(database.originals_of_copies(), std::collections::HashMap::from([(2, 1), (4, 1)]));
    }

    #[test]
    fn deleting_either_account_ends_the_copy() {
        let mut database = three_accounts();
        database.set_same_as(2, Some(1)).unwrap();
        assert!(database.remove_account(1));
        assert_eq!(database.account(2).unwrap().same_as_id(), None);

        let mut database = three_accounts();
        database.set_same_as(2, Some(1)).unwrap();
        assert!(database.remove_account(2));
        assert!(database.accounts().all(|account| account.same_as_id().is_none()));
    }

    /// What only a hand-made file holds: every invalid link is judged on
    /// the file as it is, then cleared, whatever the accounts' order.
    #[test]
    fn invalid_copies_are_cleared_and_valid_ones_kept() {
        let mut database = three_accounts();
        database.add_account("Group", "D".to_string(), AccountType::Cash, eur(0));
        let link = |database: &mut Database, id: u64, of: u64| database.account_mut(id).unwrap().same_as = Some(of);
        // 1 and 2 circle, 3 is a copy of the copy 2, 4 is a copy of nothing.
        link(&mut database, 1, 2);
        link(&mut database, 2, 1);
        link(&mut database, 3, 2);
        link(&mut database, 4, 99);
        assert_eq!(database.clear_invalid_same_as(), 4);
        assert!(database.accounts().all(|account| account.same_as_id().is_none()));

        let mut database = three_accounts();
        link(&mut database, 3, 2);
        link(&mut database, 2, 1);
        assert_eq!(database.clear_invalid_same_as(), 1, "3 copies the copy 2");
        assert_eq!(database.account(2).unwrap().same_as_id(), Some(1));
        assert_eq!(database.account(3).unwrap().same_as_id(), None);
        assert_eq!(database.clear_invalid_same_as(), 0);
    }

    fn backend_state(backend: &str, login: &str, format: u32) -> BackendState {
        BackendState {
            backend: BackendId::new(backend).unwrap(),
            login: login.into(),
            format,
            data: vec![format as u8],
            captured_at: crate::Timestamp(i64::from(format)),
        }
    }

    #[test]
    fn set_backend_state_keeps_one_state_per_backend_and_login() {
        let backend = |id| BackendId::new(id).unwrap();
        let mut database = Database::default();

        database.set_backend_state(backend_state("first", "a", 1));
        database.set_backend_state(backend_state("first", "b", 1));
        database.set_backend_state(backend_state("second", "a", 1));
        database.set_backend_state(backend_state("first", "a", 2));

        assert_eq!(
            database.backend_states,
            vec![backend_state("first", "a", 2), backend_state("first", "b", 1), backend_state("second", "a", 1)]
        );
        assert_eq!(database.backend_state(&backend("first"), "b"), Some(&backend_state("first", "b", 1)));
        assert_eq!(database.backend_state(&backend("second"), "b"), None);
        assert_eq!(database.backend_state(&backend("third"), "a"), None);
    }

    #[test]
    fn removing_a_connection_removes_the_state_of_its_login() {
        let backend = BackendId::new("first").unwrap();
        let mut database = Database::default();
        let kind = crate::ConnectionKind::FinTsPinTan(crate::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let id = database.add_bank_connection("Bank".into(), kind, backend.clone(), Some("a".into()));
        database.set_backend_state(backend_state("first", "a", 1));
        database.set_backend_state(backend_state("first", "b", 1));
        database.set_backend_state(backend_state("second", "a", 1));

        database.remove_bank_connection(id);

        assert_eq!(database.backend_states, vec![backend_state("first", "b", 1), backend_state("second", "a", 1)]);
    }

    #[test]
    fn a_state_is_removed_by_backend_and_login() {
        let mut database = Database::default();
        database.set_backend_state(backend_state("first", "a", 1));
        database.set_backend_state(backend_state("first", "b", 1));

        assert!(database.remove_backend_state(&BackendId::new("first").unwrap(), "a"));
        assert!(!database.remove_backend_state(&BackendId::new("first").unwrap(), "a"), "already gone");
        assert_eq!(database.backend_states, vec![backend_state("first", "b", 1)]);
    }

    #[test]
    fn total_balances_sums_every_account_across_every_group_within_its_own_currency() {
        let database = Database::seeded(DEMO_DAY);
        // All seeded accounts are EUR: 2345.67 + 1230.00 + 8000.00 + 1200.00 - 432.10,
        // and the depot's valuation.
        let depot = database.accounts().find(|account| account.account_type == AccountType::Depot).unwrap();
        let valuation = database.depot_valuation(depot.id).unwrap().total.unwrap();
        assert_eq!(database.total_balances(None), Ok(vec![eur(1_234_357 + valuation.minor())]));
    }

    #[test]
    fn total_balances_never_merges_different_currencies() {
        let mut database = Database::default();
        database.add_account("Euro", "Girokonto".to_string(), AccountType::Checking, eur(10_000));
        database.add_account("Dollar", "US Checking".to_string(), AccountType::Checking, usd(5_000));

        assert_eq!(database.total_balances(None), Ok(vec![eur(10_000), usd(5_000)]));
    }

    #[test]
    fn total_balances_restricts_to_the_given_account_ids() {
        let database = Database::seeded(DEMO_DAY);
        let main_balance = database.account(1).unwrap().balance;

        assert_eq!(database.total_balances(Some(&[1])), Ok(vec![main_balance]));
    }

    #[test]
    fn total_balances_reports_overflow_instead_of_wrapping() {
        let mut database = Database::default();
        database.add_account("A", "A".to_string(), AccountType::Checking, eur(i64::MAX));
        database.add_account("A", "B".to_string(), AccountType::Checking, eur(1));

        assert_eq!(database.total_balances(None), Err(MoneyError::Overflow));
    }

    #[test]
    fn account_by_iban_finds_the_matching_account() {
        let database = Database::seeded(DEMO_DAY);
        assert_eq!(database.account_by_iban("DE79123456780012340001").unwrap().id, 1);
    }

    #[test]
    fn account_by_iban_ignores_spacing_and_case() {
        let database = Database::seeded(DEMO_DAY);
        assert_eq!(database.account_by_iban(" de79 1234 5678 0012 3400 01 ").unwrap().id, 1);
    }

    #[test]
    fn account_by_iban_returns_none_when_unknown() {
        let database = Database::seeded(DEMO_DAY);
        assert!(database.account_by_iban("DE00999999999999999999").is_none());
    }

    #[test]
    fn account_by_iban_mut_allows_updating_the_matched_account() {
        let mut database = Database::seeded(DEMO_DAY);

        database.account_by_iban_mut("DE79123456780012340001").unwrap().balance = eur(100);

        assert_eq!(database.account_by_iban("DE79123456780012340001").unwrap().balance, eur(100));
    }

    #[test]
    fn add_account_creates_a_new_group_when_none_matches() {
        let mut database = Database::default();

        let id = database.add_account("Investments", "Broker".to_string(), AccountType::Investment, eur(50_000));

        assert_eq!(database.account_groups.len(), 1);
        let group = &database.account_groups[0];
        assert_eq!(group.name, "Investments");
        assert_eq!(group.accounts.len(), 1);
        assert_eq!(group.accounts[0].id, id);
        assert_eq!(group.accounts[0].name, "Broker");
        assert_eq!(group.accounts[0].account_type, AccountType::Investment);
        assert_eq!(group.accounts[0].balance, eur(50_000));
        assert_eq!(group.accounts[0].currency(), Currency::EUR);
    }

    #[test]
    fn add_account_assigns_group_ids_higher_than_any_existing_group() {
        let mut database = Database::default();
        database.add_account("First", "A".to_string(), AccountType::Checking, eur(0));
        let first_group_id = database.account_groups[0].id;

        database.add_account("Second", "B".to_string(), AccountType::Checking, eur(0));
        let second_group_id = database.account_groups.iter().find(|g| g.name == "Second").unwrap().id;

        assert!(second_group_id > first_group_id);
    }

    #[test]
    fn add_account_appends_to_an_existing_group() {
        let mut database = Database::seeded(DEMO_DAY);
        let before = database.account_groups.len();

        database.add_account("Checking Accounts", "New Checking".to_string(), AccountType::Checking, eur(0));

        assert_eq!(database.account_groups.len(), before);
        let group = database.account_groups.iter().find(|g| g.name == "Checking Accounts").unwrap();
        assert!(group.accounts.iter().any(|a| a.name == "New Checking"));
    }

    #[test]
    fn add_account_assigns_ids_higher_than_any_existing_account() {
        let mut database = Database::seeded(DEMO_DAY);
        let max_existing = database.accounts().map(|a| a.id).max().unwrap();

        let id = database.add_account("Savings", "New Savings".to_string(), AccountType::Savings, eur(0));

        assert!(id > max_existing);
    }

    #[test]
    fn remove_account_removes_only_the_matching_account() {
        let mut database = Database::seeded(DEMO_DAY);
        let total_accounts_before = database.accounts().count();

        assert!(database.remove_account(1)); // "Main Account"

        assert_eq!(database.accounts().count(), total_accounts_before - 1);
        assert!(database.accounts().all(|a| a.id != 1));
    }

    #[test]
    fn remove_account_keeps_the_group_it_leaves_empty() {
        let mut database = Database::default();
        let id = database.add_account("Solo Group", "Only Account".to_string(), AccountType::Cash, eur(0));

        assert!(database.remove_account(id));

        assert_eq!(order(&database), [("Solo Group", vec![])]);
    }

    #[test]
    fn remove_account_keeps_the_group_if_other_accounts_remain() {
        let mut database = Database::seeded(DEMO_DAY);

        // "Main Account" (id 1) and "Joint Account" (id 2) both live in
        // "Checking Accounts"; removing one should leave the group in place.
        database.remove_account(1);

        assert!(database.account_groups.iter().any(|g| g.name == "Checking Accounts"));
    }

    #[test]
    fn remove_account_removes_its_transactions_and_forgets_their_origin() {
        let mut database = Database::seeded(DEMO_DAY);
        assert!(database.transactions.iter().any(|tx| tx.account_id == 1));
        let moved = database.transactions.iter().position(|tx| tx.account_id == 2).unwrap();
        database.transactions.make_mut(moved).provenance.origin_account_id = Some(1);

        database.remove_account(1);

        assert!(database.transactions.iter().all(|tx| tx.account_id != 1));
        assert_eq!(database.transactions[moved].provenance.origin_account_id, None, "moved away before: stays");
    }

    #[test]
    fn remove_account_removes_what_its_statements_said() {
        let mut database = Database::seeded(DEMO_DAY);
        let record = |account_id| StatementRecord { account_id, day: DEMO_DAY, extras: BankExtras::default() };
        database.statement_records = vec![record(1), record(2), record(1)];

        database.remove_account(1);

        assert_eq!(database.statement_records, [record(2)]);
    }

    #[test]
    fn remove_account_returns_false_for_an_unknown_id() {
        let mut database = Database::seeded(DEMO_DAY);
        assert!(!database.remove_account(999_999));
    }

    #[test]
    fn account_mut_allows_editing_an_existing_account_in_place() {
        let mut database = Database::seeded(DEMO_DAY);

        database.account_mut(1).unwrap().name = "Renamed".to_string();

        assert_eq!(database.account(1).unwrap().name, "Renamed");
    }

    #[test]
    fn account_lookup_returns_none_for_an_unknown_id() {
        let mut database = Database::seeded(DEMO_DAY);
        assert!(database.account(999_999).is_none());
        assert!(database.account_mut(999_999).is_none());
    }

    #[test]
    fn rename_group_renames_the_matching_group() {
        let mut database = Database::seeded(DEMO_DAY);
        let group_id = database.account_groups[0].id;

        assert_eq!(database.rename_group(group_id, "  Renamed Group "), Ok(()));

        assert_eq!(database.account_groups[0].name, "Renamed Group");
    }

    #[test]
    fn rename_group_refuses_an_unknown_id() {
        let mut database = Database::seeded(DEMO_DAY);
        assert_eq!(database.rename_group(999_999, "X"), Err(GroupNameError::UnknownGroup));
    }

    #[test]
    fn rename_group_refuses_a_name_another_group_has_and_empty_names() {
        let mut database = Database::default();
        let daily = database.add_account("Daily", "Giro".to_string(), AccountType::Checking, eur(0));
        let savings = database.add_account("Savings", "Box".to_string(), AccountType::Savings, eur(0));
        let savings_group = database.account_groups[1].id;
        let before = database.clone();

        assert_eq!(database.rename_group(savings_group, "Daily"), Err(GroupNameError::Taken));
        assert_eq!(database.rename_group(savings_group, " Daily "), Err(GroupNameError::Taken));
        assert_eq!(database.rename_group(savings_group, "  "), Err(GroupNameError::Empty));
        assert_eq!(database, before, "nothing changed");

        // Its own name is fine, and so the groups stay distinguishable.
        assert_eq!(database.rename_group(savings_group, "Savings"), Ok(()));
        assert!(database.move_account_to_group(daily, "Savings"));
        assert_eq!(order(&database), [("Daily", vec![]), ("Savings", vec!["Box", "Giro"])]);
        assert_eq!(database.group_of(savings).map(|group| group.id), Some(savings_group));
    }

    /// The groups by name, each with its accounts' names, in order.
    fn order(database: &Database) -> Vec<(&str, Vec<&str>)> {
        database
            .account_groups
            .iter()
            .map(|group| (group.name.as_str(), group.accounts.iter().map(|account| account.name.as_str()).collect()))
            .collect()
    }

    /// Groups "A" (accounts a1, a2, a3), "B" (b1) and the empty "C"; the
    /// ids of the groups and of the accounts.
    fn arranged() -> (Database, [u64; 3], [u64; 4]) {
        let mut database = Database::default();
        let mut add = |group, name: &str| database.add_account(group, name.to_string(), AccountType::Cash, eur(0));
        let accounts = [add("A", "a1"), add("A", "a2"), add("A", "a3"), add("B", "b1")];
        let empty = database.add_group("C").unwrap();
        let groups = [database.account_groups[0].id, database.account_groups[1].id, empty];
        (database, groups, accounts)
    }

    #[test]
    fn add_group_adds_an_empty_group_last() {
        let (mut database, groups, _) = arranged();

        let id = database.add_group("  New Group ").unwrap();

        assert_eq!(order(&database).last(), Some(&("New Group", vec![])));
        assert!(!groups.contains(&id));
        assert!(!database.group(id).unwrap().show_total, "off until the user wants it");
    }

    #[test]
    fn add_group_refuses_empty_and_taken_names() {
        let (mut database, ..) = arranged();
        let before = database.clone();

        for name in ["", "  \t"] {
            assert_eq!(database.add_group(name), Err(GroupNameError::Empty));
        }
        // Also an empty group's name.
        for name in ["A", " C "] {
            assert_eq!(database.add_group(name), Err(GroupNameError::Taken));
        }
        assert_eq!(database, before, "nothing changed");
    }

    #[test]
    fn a_removed_group_s_id_is_not_used_again() {
        let (mut database, [_, _, empty], _) = arranged();
        assert_eq!(database.remove_empty_group(empty), Ok(()));
        assert!(database.add_group("C").unwrap() > empty);
    }

    #[test]
    fn only_an_empty_group_can_be_removed() {
        let (mut database, [with_accounts, _, empty], _) = arranged();
        database.set_scope_period_mode(PeriodOwner::Group(empty), Some(PeriodMode::CalendarMonth)).unwrap();
        let before = database.clone();

        assert_eq!(database.remove_empty_group(with_accounts), Err(ArrangeError::GroupNotEmpty));
        assert_eq!(database.remove_empty_group(999), Err(ArrangeError::UnknownGroup));
        assert_eq!(database, before, "nothing changed");

        assert_eq!(database.remove_empty_group(empty), Ok(()));
        assert!(database.group(empty).is_none());
        assert!(database.report_settings.scope_periods.is_empty(), "its report period goes with it");
    }

    #[test]
    fn an_account_can_be_placed_anywhere() {
        let (database, [a, b, c], [a1, a2, a3, b1]) = arranged();
        type Order = [(&'static str, Vec<&'static str>); 3];
        let cases: [(u64, u64, Option<u64>, Order); 7] = [
            (a3, a, Some(a1), [("A", vec!["a3", "a1", "a2"]), ("B", vec!["b1"]), ("C", vec![])]),
            (a1, a, Some(a3), [("A", vec!["a2", "a1", "a3"]), ("B", vec!["b1"]), ("C", vec![])]),
            (a1, a, None, [("A", vec!["a2", "a3", "a1"]), ("B", vec!["b1"]), ("C", vec![])]),
            (a2, b, Some(b1), [("A", vec!["a1", "a3"]), ("B", vec!["a2", "b1"]), ("C", vec![])]),
            (a2, b, None, [("A", vec!["a1", "a3"]), ("B", vec!["b1", "a2"]), ("C", vec![])]),
            (a2, c, None, [("A", vec!["a1", "a3"]), ("B", vec!["b1"]), ("C", vec!["a2"])]),
            (b1, a, Some(a2), [("A", vec!["a1", "b1", "a2", "a3"]), ("B", vec![]), ("C", vec![])]),
        ];
        for (account, group, before, expected) in cases {
            let mut database = database.clone();
            assert_eq!(database.place_account(account, group, before), Ok(true));
            assert_eq!(order(&database), expected, "account {account} in group {group} before {before:?}");
        }
    }

    #[test]
    fn placing_an_account_where_it_is_changes_nothing() {
        let (mut database, [a, b, _], [a1, a2, a3, b1]) = arranged();
        let before = database.clone();
        for (account, group, place) in [(a1, a, Some(a1)), (a1, a, Some(a2)), (a3, a, None), (b1, b, None)] {
            assert_eq!(database.place_account(account, group, place), Ok(false));
            assert_eq!(database, before);
        }
    }

    #[test]
    fn placing_an_account_at_a_place_that_is_gone_changes_nothing() {
        let (mut database, [a, b, _], [a1, a2, _, b1]) = arranged();
        let before = database.clone();
        for (account, group, place, error) in [
            (999, a, None, ArrangeError::UnknownAccount),
            (a1, 999, None, ArrangeError::UnknownGroup),
            (a1, a, Some(999), ArrangeError::UnknownPlace),
            // In another group than the one named.
            (a1, b, Some(a2), ArrangeError::UnknownPlace),
            (a1, a, Some(b1), ArrangeError::UnknownPlace),
            (a1, b, Some(a1), ArrangeError::UnknownPlace),
        ] {
            assert_eq!(database.place_account(account, group, place), Err(error));
            assert_eq!(database, before);
        }
    }

    #[test]
    fn a_group_can_be_placed_anywhere_with_its_accounts() {
        let (database, [a, b, c], _) = arranged();
        for (group, before, expected) in [
            (c, Some(a), ["C", "A", "B"]),
            (a, Some(c), ["B", "A", "C"]),
            (a, None, ["B", "C", "A"]),
            (b, Some(a), ["B", "A", "C"]),
        ] {
            let mut database = database.clone();
            assert_eq!(database.place_group(group, before), Ok(true));
            assert_eq!(database.account_groups.iter().map(|group| group.name.as_str()).collect::<Vec<_>>(), expected);
            assert_eq!(database.group(a).unwrap().accounts.len(), 3, "its accounts come along");
        }
    }

    #[test]
    fn placing_a_group_where_it_is_or_at_a_place_that_is_gone_changes_nothing() {
        let (mut database, [a, b, c], [a1, ..]) = arranged();
        let before = database.clone();
        for (group, place, result) in [
            (a, Some(a), Ok(false)),
            (a, Some(b), Ok(false)),
            (c, None, Ok(false)),
            (999, None, Err(ArrangeError::UnknownGroup)),
            (a, Some(999), Err(ArrangeError::UnknownPlace)),
        ] {
            assert_eq!(database.place_group(group, place), result);
            assert_eq!(database, before);
        }
        assert!(database.account(a1).is_some());
    }

    /// Any sequence of moves keeps every account and group exactly once, and
    /// everything that refers to them.
    #[test]
    fn random_moves_lose_nothing() {
        let mut database = Database::seeded(DEMO_DAY);
        database.add_group("Empty").unwrap();
        let mut sorted: Vec<Account> = database.accounts().cloned().collect();
        sorted.sort_by_key(|account| account.id);
        let untouched = database.clone();
        let groups: Vec<u64> = database.account_groups.iter().map(|group| group.id).collect();
        let accounts: Vec<u64> = sorted.iter().map(|account| account.id).collect();
        // A fixed sequence (a linear congruential generator).
        let mut state = 7_u64;
        let mut pick = |from: &[u64]| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            from[(state >> 33) as usize % from.len()]
        };
        for round in 0..2_000 {
            let (group, other, account, place) = (pick(&groups), pick(&groups), pick(&accounts), pick(&accounts));
            // Many of these places don't exist: refused, changing nothing.
            let _ = match round % 3 {
                0 => database.place_account(account, group, None),
                1 => database.place_account(account, group, Some(place)),
                _ => database.place_group(group, Some(other)),
            };
            let mut now: Vec<Account> = database.accounts().cloned().collect();
            now.sort_by_key(|account| account.id);
            assert_eq!(now, sorted, "round {round}");
        }
        assert_ne!(database.account_groups, untouched.account_groups, "they did move");
        let mut now: Vec<u64> = database.account_groups.iter().map(|group| group.id).collect();
        now.sort_unstable();
        assert_eq!(now, groups);
        database.account_groups = untouched.account_groups.clone();
        assert_eq!(database, untouched, "nothing but the order and the groups changed");
    }

    #[test]
    fn ids_are_not_reused_after_deleting_the_newest_entity() {
        let mut database = Database::default();
        database.add_account("A", "First".to_string(), AccountType::Cash, eur(0));
        let newest = database.add_account("B", "Second".to_string(), AccountType::Cash, eur(0));
        let newest_group = database.account_groups[1].id;
        let first_tx = database.add_transaction(newest, tx(eur(1), (2026, 5, 1))).unwrap();
        let newest_tx = database.add_transaction(newest, tx(eur(2), (2026, 5, 2))).unwrap();
        database.remove_transaction(newest_tx).unwrap();
        database.remove_account(newest);
        database.remove_empty_group(newest_group).unwrap();

        let account = database.add_account("C", "Third".to_string(), AccountType::Cash, eur(0));
        let transaction = database.add_transaction(account, tx(eur(3), (2026, 5, 3))).unwrap();

        assert!(account > newest);
        assert!(database.account_groups.iter().all(|g| g.id > newest_group || g.name == "A"));
        assert!(transaction > newest_tx && newest_tx > first_tx);
    }

    #[test]
    fn demo_ids_are_not_reused_after_deleting_the_newest_demo_entity() {
        let mut database = Database::seeded(DEMO_DAY);
        let newest_account = database.accounts().map(|a| a.id).max().unwrap();
        let newest_tx = database.transactions.iter().map(|tx| tx.id).max().unwrap();
        database.remove_transaction(newest_tx).unwrap();
        database.remove_account(newest_account);

        let account = database.add_account("New", "Account".to_string(), AccountType::Cash, eur(0));
        let transaction = database.add_transaction(account, tx(eur(1), (2026, 5, 1))).unwrap();

        assert!(account > newest_account);
        assert!(transaction > newest_tx);
    }

    #[test]
    fn removing_a_transaction_removes_its_attachments() {
        let mut database = Database::default();
        let account = database.add_account("A", "Giro".to_string(), AccountType::Checking, eur(0));
        let id = database.add_transaction(account, tx(eur(1), (2026, 5, 1))).unwrap();
        let receipt = |id, transaction_id| Attachment {
            id,
            kind: AttachmentKind::Receipt,
            account_id: None,
            transaction_id,
            file_name: "receipt.pdf".into(),
            media_type: "application/pdf".into(),
            size: 1,
            content_hash: [0; 32],
            blob_id: BlobId([id as u8; 16]),
            blob_key: crate::BlobKey::from_bytes(&[0; 32]),
            statement: None,
            created_at: Timestamp(0),
        };
        database.attachments.push(receipt(1, Some(id)));
        database.attachments.push(receipt(2, None));

        database.remove_transaction(id).unwrap();

        assert_eq!(database.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [2]);

        // Several at once: only theirs go.
        let (a, b, c) = (
            database.add_transaction(account, tx(eur(1), (2026, 5, 2))).unwrap(),
            database.add_transaction(account, tx(eur(1), (2026, 5, 3))).unwrap(),
            database.add_transaction(account, tx(eur(1), (2026, 5, 4))).unwrap(),
        );
        database.attachments.extend([receipt(3, Some(a)), receipt(4, Some(b)), receipt(5, Some(c))]);
        database.remove_transactions(&[a, c].into()).unwrap();
        assert_eq!(database.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn restoring_a_snapshot_after_removing_an_account_brings_its_attachments_back() {
        let mut database = Database::default();
        let account = database.add_account("A", "Giro".to_string(), AccountType::Checking, eur(0));
        let id = database.add_transaction(account, tx(eur(1), (2026, 5, 1))).unwrap();
        database.attachments.push(Attachment {
            id: 1,
            kind: AttachmentKind::Receipt,
            account_id: None,
            transaction_id: Some(id),
            file_name: "receipt.pdf".into(),
            media_type: "application/pdf".into(),
            size: 1,
            content_hash: [0; 32],
            blob_id: BlobId([7; 16]),
            blob_key: crate::BlobKey::from_bytes(&[0; 32]),
            statement: None,
            created_at: Timestamp(0),
        });
        // The app's undo keeps the version from before the change.
        let before = database.clone();

        database.remove_account(account);
        assert!(database.referenced_blobs().is_empty(), "the blob is garbage now");
        let restored = before;

        assert!(restored.referenced_blobs().contains(&BlobId([7; 16])), "collected garbage would lose it");
        assert_eq!(restored.transaction(id).map(|tx| tx.account_id), Some(account));
    }

    #[test]
    fn move_account_to_group_relocates_the_account_and_keeps_the_old_group() {
        let mut database = Database::default();
        let id = database.add_account("Old Group", "Solo Account".to_string(), AccountType::Cash, eur(0));

        assert!(database.move_account_to_group(id, "New Group"));

        assert_eq!(order(&database), [("Old Group", vec![]), ("New Group", vec!["Solo Account"])]);
        assert!(database.move_account_to_group(id, "New Group"), "already there");
        assert_eq!(order(&database).len(), 2);
    }

    #[test]
    fn move_account_to_group_returns_false_for_an_unknown_account() {
        let mut database = Database::seeded(DEMO_DAY);
        assert!(!database.move_account_to_group(999_999, "Somewhere"));
    }

    #[test]
    fn transactions_newest_first_filters_to_the_given_accounts() {
        let database = Database::seeded(DEMO_DAY);

        let all = database.transactions_newest_first(None);
        let just_main = database.transactions_newest_first(Some(&[1]));

        assert!(!just_main.is_empty());
        assert!(just_main.len() < all.len());
        assert!(just_main.iter().all(|tx| tx.account_id == 1));
    }

    #[test]
    fn the_overviews_figures_from_one_pass_equal_the_separate_ones() {
        let generated = crate::test_support::big_database(crate::test_support::BigDatabase {
            accounts: 3,
            years: 2,
            per_month: 10,
        });
        for database in [Database::seeded(DEMO_DAY), generated, Database::default()] {
            for scope in [None, Some(&[1][..]), Some(&[2, 3][..])] {
                for period in [BalancePeriod::Day, BalancePeriod::Month, BalancePeriod::Year] {
                    let figures = database.overview_figures(scope, period);

                    assert_eq!(figures.totals, database.total_balances(scope));
                    assert_eq!(figures.history, database.balance_history(scope, period));
                }
            }
        }
    }

    #[test]
    fn the_overviews_income_and_spending_leave_out_transfers_between_the_accounts_shown() {
        let mut database = Database::empty();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let savings = database.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
        database.account_mut(savings).unwrap().iban = Some("DE02120300000000202051".into());
        let salary = named_tx("Employer", eur(300_000), (2026, 5, 1));
        let sent = Transaction {
            counterparty_iban: Some("DE02120300000000202051".into()),
            ..named_tx("Me", eur(-100_000), (2026, 5, 2))
        };
        let arrived = named_tx("Me", eur(100_000), (2026, 5, 2));
        for (account, tx) in [(giro, salary), (giro, sent), (savings, arrived)] {
            database.add_transaction(account, tx).unwrap();
        }

        // The Overview's source, as the Reports tab's.
        let analysis = crate::reports::Analysis::build(&database, Date::new(2026, 5, 20).unwrap());
        let all = crate::reports::ReportScope::All;
        let change = analysis.period_change(all, analysis.current_period(all)).unwrap().unwrap();

        assert_eq!((change.income, change.spending), (eur(300_000), eur(0)));
        assert_eq!(change.moved.map(|moved| (moved.moved_in, moved.moved_out)), Ok((eur(0), eur(0))));
    }

    #[test]
    fn balance_history_ends_on_the_current_total_balance() {
        let database = Database::seeded(DEMO_DAY);
        let balances = database.balance_history(None, BalancePeriod::Month).unwrap();
        let totals = database.total_balances(None).unwrap();

        assert_eq!(balances.last().map(|b| b.balance), Some(totals[0]));
    }

    #[test]
    fn balance_history_has_one_point_per_month_between_earliest_and_latest_transaction() {
        let database = Database {
            transactions: vec![
                tx(eur(10_000), (2026, 3, 1)),
                tx(eur(-5_000), (2026, 4, 1)),
                tx(eur(2_500), (2026, 4, 15)),
            ]
            .into(),
            ..Database::default()
        };

        let balances = database.balance_history(None, BalancePeriod::Month).unwrap();

        assert_eq!(balances.len(), 2);
        assert_eq!(balances[0].period_start, Date::new(2026, 3, 1).unwrap());
        assert_eq!(balances[1].period_start, Date::new(2026, 4, 1).unwrap());
        // Ending balance is 0 (no accounts); April's transactions net to
        // -25, so March's end-balance must be 25 higher than April's.
        assert_eq!(balances[1].balance, eur(0));
        assert_eq!(balances[0].balance, eur(2_500));
    }

    /// The account's balance is the booked one: what the bank only announced
    /// neither shifts the past nor adds a period of its own.
    #[test]
    fn balance_history_counts_booked_transactions_only() {
        let mut database = Database::default();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(1_000_000));
        let on = |status, amount, date| Transaction { account_id: account, status, ..tx(amount, date) };
        database.transactions = vec![
            on(BookingStatus::Booked, eur(800_000), (2026, 3, 1)),
            on(BookingStatus::Booked, eur(-50_000), (2026, 4, 10)),
            on(BookingStatus::Pending, eur(300_000), (2026, 4, 28)),
            on(BookingStatus::Future, eur(-70_000), (2026, 5, 2)),
        ]
        .into();

        let balances = database.balance_history(None, BalancePeriod::Month).unwrap();

        let months: Vec<(u32, Money)> = balances.iter().map(|p| (p.period_start.month(), p.balance)).collect();
        assert_eq!(months, [(3, eur(1_050_000)), (4, eur(1_000_000))]);
        assert_eq!(database.overview_figures(Some(&[account]), BalancePeriod::Month).history, Ok(balances));
    }

    #[test]
    fn balance_history_fills_a_gap_period_with_a_flat_carried_over_balance() {
        let database = Database {
            // February has no transactions at all.
            transactions: vec![tx(eur(1_000), (2026, 1, 15)), tx(eur(3_000), (2026, 3, 15))].into(),
            ..Database::default()
        };

        let balances = database.balance_history(None, BalancePeriod::Month).unwrap();

        assert_eq!(balances.len(), 3);
        assert_eq!(balances[1].period_start, Date::new(2026, 2, 1).unwrap());
        assert_eq!(balances[2].balance, eur(0));
        assert_eq!(balances[1].balance, balances[0].balance);
        assert_eq!(balances[0].balance, eur(-3_000));
    }

    #[test]
    fn balance_history_groups_by_the_requested_period() {
        let database = Database {
            transactions: vec![
                tx(eur(1_000), (2026, 1, 5)),
                tx(eur(2_000), (2026, 2, 10)),
                tx(eur(3_000), (2027, 1, 1)),
            ]
            .into(),
            ..Database::default()
        };

        // January and February 2026 fall in the same quarter; the three
        // gap quarters before 2027's Q1 are filled in flat.
        let quarters = database.balance_history(None, BalancePeriod::Quarter).unwrap();
        let starts: Vec<(i32, u32)> =
            quarters.iter().map(|q| (q.period_start.year(), q.period_start.month())).collect();
        assert_eq!(starts, vec![(2026, 1), (2026, 4), (2026, 7), (2026, 10), (2027, 1)]);
        assert!(quarters[1..4].iter().all(|q| q.balance == quarters[0].balance));

        let years = database.balance_history(None, BalancePeriod::Year).unwrap();
        assert_eq!(years.len(), 2);
        assert_eq!(years[0].period_start, Date::new(2026, 1, 1).unwrap());
        assert_eq!(years[0].balance, eur(-3_000));
        assert_eq!(years[1].balance, eur(0));
    }

    #[test]
    fn balance_history_daily_and_weekly_grouping_agree_on_a_single_transaction() {
        let database = Database { transactions: vec![tx(eur(4_200), (2026, 5, 6))].into(), ..Database::default() };

        let daily = database.balance_history(None, BalancePeriod::Day).unwrap();
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].period_start, Date::new(2026, 5, 6).unwrap());

        // 2026-05-04 is the Monday of that week.
        let weekly = database.balance_history(None, BalancePeriod::Week).unwrap();
        assert_eq!(weekly.len(), 1);
        assert_eq!(weekly[0].period_start, Date::new(2026, 5, 4).unwrap());
    }

    #[test]
    fn weekly_balance_history_has_one_point_per_week() {
        let mut database = Database::default();
        let account = database.add_account("A", "Giro".to_string(), AccountType::Checking, eur(0));
        database.add_transaction(account, tx(eur(100), (2026, 5, 6))).unwrap();
        database.add_transaction(account, tx(eur(50), (2026, 5, 21))).unwrap();

        let weekly = database.balance_history(None, BalancePeriod::Week).unwrap();

        let starts: Vec<Date> = weekly.iter().map(|point| point.period_start).collect();
        let monday = |day| Date::new(2026, 5, day).unwrap();
        assert_eq!(starts, [monday(4), monday(11), monday(18)]);
        let balances: Vec<Money> = weekly.iter().map(|point| point.balance).collect();
        assert_eq!(balances, [eur(100), eur(100), eur(150)]);
    }

    #[test]
    fn balance_history_is_bounded_whatever_the_dates() {
        let mut database = Database::default();
        let account = database.add_account("A", "Giro".to_string(), AccountType::Checking, eur(0));
        for date in [(1900, 1, 1), (2026, 5, 6), (9999, 12, 31)] {
            database.add_transaction(account, tx(eur(1), date)).unwrap();
        }

        for period in [BalancePeriod::Day, BalancePeriod::Week, BalancePeriod::Month, BalancePeriod::Quarter] {
            let history = database.balance_history(None, period).unwrap();
            assert_eq!(history.len(), MAX_BALANCE_POINTS, "{period:?}");
            assert_eq!(history.last().unwrap().balance, eur(3), "{period:?}: ends at the current balance");
        }
        let yearly = database.balance_history(None, BalancePeriod::Year).unwrap();
        assert_eq!(yearly.len(), MAX_BALANCE_POINTS);
        assert_eq!(yearly.last().unwrap().period_start, Date::new(9999, 1, 1).unwrap());
    }

    #[test]
    fn balance_history_keeps_each_currency_in_its_own_series() {
        let mut database = Database::default();
        let usd_account = database.add_account("A", "Dollar".to_string(), AccountType::Checking, usd(1_000));
        database.add_transaction(usd_account, tx(usd(300), (2026, 5, 1))).unwrap();
        database.transactions.push(tx(eur(500), (2026, 5, 2)));

        let history = database.balance_history(None, BalancePeriod::Month).unwrap();

        let balances: Vec<Money> = history.iter().map(|b| b.balance).collect();
        assert_eq!(balances, vec![eur(0), usd(1_300)]);
    }

    #[test]
    fn transactions_newest_first_sorts_by_date_and_keeps_the_order_within_a_day() {
        let database = Database {
            transactions: vec![
                named_tx("A", eur(10_000), (2026, 3, 1)),
                named_tx("B", eur(-5_000), (2026, 4, 15)),
                named_tx("C", eur(2_500), (2026, 4, 15)),
                named_tx("D", eur(2_500), (2026, 4, 1)),
            ]
            .into(),
            ..Database::default()
        };

        let order: Vec<&str> =
            database.transactions_newest_first(None).iter().map(|tx| tx.counterparty.as_str()).collect();

        assert_eq!(order, ["B", "C", "D", "A"]);
    }

    #[test]
    fn account_deletion_counts_what_goes_with_the_account() {
        let mut database = Database::default();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        let other = database.add_account("Bank", "Other".into(), AccountType::Checking, eur(0));
        database.add_transaction(giro, tx(eur(100), (2026, 5, 1))).unwrap();
        database.add_transaction(giro, tx(eur(200), (2026, 5, 2))).unwrap();
        database.add_transaction(other, tx(eur(300), (2026, 5, 3))).unwrap();

        let deletion = database.account_deletion(giro).unwrap();

        assert_eq!(
            deletion,
            AccountDeletion {
                transactions: 2,
                documents: 0,
                linked: false,
                payment_orders: 0,
                ..AccountDeletion::default()
            }
        );
        assert_eq!(database.account_deletion(999), None);
    }

    #[test]
    fn forgetting_dismissed_bookings_affects_only_that_account() {
        let mut database = Database::default();
        let dismissed = |account_id| crate::DismissedBooking {
            account_id,
            booking_date: Date::new(2026, 5, 1).unwrap(),
            amount: eur(100),
            booked: true,
            bank_ref: Some("REF".into()),
            fingerprint: None,
            source: TransactionSource::BankSync { connection_id: 1 },
            cross_keys: Vec::new(),
        };
        database.dismissed_bookings = vec![dismissed(1), dismissed(1), dismissed(2)];

        assert_eq!(database.dismissed_booking_counts().get(&1), Some(&2));
        assert_eq!(database.forget_dismissed_bookings(1), 2);
        assert_eq!(database.forget_dismissed_bookings(1), 0);
        assert_eq!(database.dismissed_bookings.len(), 1);
        assert_eq!(database.dismissed_booking_counts().get(&1), None);
    }

    #[test]
    fn add_transaction_assigns_an_id_and_increases_the_account_balance() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));

        let id = database.add_transaction(account_id, tx(eur(2_500), (2026, 5, 1))).unwrap();

        assert_eq!(database.transaction(id).unwrap().account_id, account_id);
        assert_eq!(database.account(account_id).unwrap().balance, eur(12_500));
    }

    #[test]
    fn add_transaction_assigns_ids_higher_than_any_existing_transaction() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        database.transactions.push(Transaction { id: 7, account_id, ..Transaction::default() });

        assert_eq!(database.add_transaction(account_id, Transaction::default()), Ok(8));
    }

    #[test]
    fn add_transaction_in_a_foreign_currency_leaves_the_balance_alone() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));

        database.add_transaction(account_id, tx(usd(2_500), (2026, 5, 1))).unwrap();

        assert_eq!(database.account(account_id).unwrap().balance, eur(10_000));
        assert_eq!(database.transactions.len(), 1);
    }

    #[test]
    fn add_transaction_that_would_overflow_the_balance_changes_nothing() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(i64::MAX));

        let result = database.add_transaction(account_id, tx(eur(1), (2026, 5, 1)));

        assert_eq!(result, Err(MoneyError::Overflow));
        assert!(database.transactions.is_empty());
        assert_eq!(database.account(account_id).unwrap().balance, eur(i64::MAX));
    }

    #[test]
    fn update_transaction_adjusts_the_balance_by_the_amount_difference() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));
        let id = database.add_transaction(account_id, tx(eur(2_500), (2026, 5, 1))).unwrap();

        assert_eq!(database.update_transaction(id, account_id, tx(eur(4_000), (2026, 5, 1))), Ok(true));

        assert_eq!(database.account(account_id).unwrap().balance, eur(14_000));
    }

    #[test]
    fn update_transaction_moves_balance_between_accounts_when_the_account_changes() {
        let mut database = Database::default();
        let checking = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));
        let savings = database.add_account("Personal", "Savings".to_string(), AccountType::Savings, eur(5_000));
        let id = database.add_transaction(checking, tx(eur(2_500), (2026, 5, 1))).unwrap();

        database.update_transaction(id, savings, tx(eur(2_500), (2026, 5, 1))).unwrap();

        assert_eq!(database.transaction(id).unwrap().account_id, savings);
        assert_eq!(database.account(checking).unwrap().balance, eur(10_000));
        assert_eq!(database.account(savings).unwrap().balance, eur(7_500));
    }

    #[test]
    fn update_transaction_that_would_overflow_changes_nothing() {
        let mut database = Database::default();
        let checking = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let full = database.add_account("Personal", "Full".to_string(), AccountType::Savings, eur(i64::MAX));
        let id = database.add_transaction(checking, tx(eur(2_500), (2026, 5, 1))).unwrap();

        let result = database.update_transaction(id, full, tx(eur(2_500), (2026, 5, 1)));

        assert_eq!(result, Err(MoneyError::Overflow));
        assert_eq!(database.transaction(id).unwrap().account_id, checking);
        assert_eq!(database.account(checking).unwrap().balance, eur(2_500));
        assert_eq!(database.account(full).unwrap().balance, eur(i64::MAX));
    }

    #[test]
    fn update_transaction_returns_false_for_an_unknown_id() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));

        assert_eq!(database.update_transaction(999_999, account_id, Transaction::default()), Ok(false));
    }

    #[test]
    fn remove_transaction_decreases_the_account_balance() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));
        let id = database.add_transaction(account_id, tx(eur(2_500), (2026, 5, 1))).unwrap();

        assert_eq!(database.remove_transaction(id), Ok(true));

        assert_eq!(database.account(account_id).unwrap().balance, eur(10_000));
        assert!(database.transaction(id).is_none());
    }

    #[test]
    fn remove_transaction_returns_false_for_an_unknown_id() {
        assert_eq!(Database::default().remove_transaction(999_999), Ok(false));
    }

    #[test]
    fn transactions_with_ids_finds_exactly_the_stored_ones_in_stored_order() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let ids: Vec<u64> =
            (1..=4).map(|day| database.add_transaction(account_id, tx(eur(100), (2026, 5, day))).unwrap()).collect();
        let found = |wanted: &[u64]| -> Vec<u64> {
            let wanted: HashSet<u64> = wanted.iter().copied().collect();
            database.transactions_with_ids(&wanted).map(|tx| tx.id).collect()
        };

        assert_eq!(found(&[ids[3], 999_999, ids[1]]), [ids[1], ids[3]], "unknown ids skipped");
        assert_eq!(found(&ids), ids);
        assert_eq!(found(&[]), Vec::<u64>::new());
        assert_eq!(found(&[999_999]), Vec::<u64>::new());
    }

    #[test]
    fn a_batch_marks_only_the_given_transactions_as_reviewed() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let ids: Vec<u64> =
            (1..=3).map(|day| database.add_transaction(account_id, tx(eur(100), (2026, 5, day))).unwrap()).collect();
        database.transaction_mut(ids[1]).unwrap().checkmark = true;

        let changed = database.set_transactions_reviewed(&[ids[0], ids[1], 999_999].into(), true);

        assert_eq!(changed, 1, "the second one already was, the unknown id is ignored");
        let reviewed: Vec<bool> = ids.iter().map(|id| database.transaction(*id).unwrap().checkmark).collect();
        assert_eq!(reviewed, [true, true, false]);
        assert_eq!(database.set_transactions_reviewed(&[ids[0]].into(), false), 1);
    }

    /// A possible duplicate an import marked stays marked until the user
    /// confirms it (marks it reviewed) or changes it; marking it unreviewed
    /// again doesn't bring the mark back, and other edits aren't touched.
    #[test]
    fn reviewing_or_editing_a_possible_duplicate_takes_its_mark_off() {
        use kontofux_model::extras::keys;
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let marked = |mut tx: Transaction| {
            let mut extras = tx.extras.edit();
            extras.mark(keys::POSSIBLE_DUPLICATE, true).text(keys::CARD_HOLDER, "Erika Mustermann");
            tx.extras = extras.build();
            tx
        };
        let ids: Vec<u64> = (1..=3)
            .map(|day| database.add_transaction(account_id, marked(tx(eur(100), (2026, 5, day)))).unwrap())
            .collect();
        let flagged = |db: &Database, id| db.transaction(id).unwrap().extras.has(keys::POSSIBLE_DUPLICATE);

        database.transaction_mut(ids[0]).unwrap().checkmark = true;
        database.set_transactions_reviewed(&[ids[0]].into(), false);
        assert!(flagged(&database, ids[0]), "unreviewed is no confirmation");
        database.set_transactions_reviewed(&[ids[0]].into(), true);
        assert!(!flagged(&database, ids[0]));
        let holder = database.transaction(ids[0]).unwrap().extras.text(keys::CARD_HOLDER);
        assert_eq!(holder, Some("Erika Mustermann"), "the rest of the extras stays");

        let same = (*database.transaction(ids[1]).unwrap()).clone();
        database.update_transaction(ids[1], account_id, same.clone()).unwrap();
        assert!(flagged(&database, ids[1]), "saved unchanged: still to be looked at");
        database.update_transaction(ids[1], account_id, Transaction { purpose: "Rent".into(), ..same }).unwrap();
        assert!(!flagged(&database, ids[1]));
        assert!(flagged(&database, ids[2]));
    }

    #[test]
    fn a_reviewed_batch_that_changes_nothing_is_recognised_beforehand() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let ids: Vec<u64> =
            (1..=2).map(|day| database.add_transaction(account_id, tx(eur(100), (2026, 5, day))).unwrap()).collect();
        database.transaction_mut(ids[0]).unwrap().checkmark = true;

        assert!(!database.would_change_reviewed(&[ids[0], 999_999].into(), true), "already reviewed");
        assert!(!database.would_change_reviewed(&[ids[1]].into(), false), "already unreviewed");
        assert!(!database.would_change_reviewed(&HashSet::new(), true), "nothing selected");
        assert!(database.would_change_reviewed(&[ids[0], ids[1]].into(), true), "the second one changes");
        assert!(database.would_change_reviewed(&[ids[0], ids[1]].into(), false), "the first one changes");
    }

    #[test]
    fn removing_several_transactions_backs_out_every_amount_at_once() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(10_000));
        let a = database.add_transaction(account_id, tx(eur(2_500), (2026, 5, 1))).unwrap();
        let b = database.add_transaction(account_id, tx(eur(-1_000), (2026, 5, 2))).unwrap();
        let c = database.add_transaction(account_id, tx(eur(300), (2026, 5, 3))).unwrap();

        assert_eq!(database.remove_transactions(&[a, b, 999_999].into()), Ok(2));

        assert_eq!(database.account(account_id).unwrap().balance, eur(10_000 + 300));
        assert!(database.transaction(a).is_none() && database.transaction(b).is_none());
        assert!(database.transaction(c).is_some());
    }

    #[test]
    fn removing_several_transactions_changes_nothing_when_a_balance_would_overflow() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let a = database.add_transaction(account_id, tx(eur(-5), (2026, 5, 1))).unwrap();
        let b = database.add_transaction(account_id, tx(eur(-7), (2026, 5, 2))).unwrap();
        // Backing out -12 from a full balance can't be stored.
        database.account_mut(account_id).unwrap().balance = eur(i64::MAX - 6);
        let before = database.clone();

        assert_eq!(database.remove_transactions(&[a, b].into()), Err(MoneyError::Overflow));

        assert_eq!(database, before);
    }

    #[test]
    fn transaction_mut_allows_editing_an_existing_transaction_in_place() {
        let mut database = Database::default();
        let account_id = database.add_account("Personal", "Checking".to_string(), AccountType::Checking, eur(0));
        let id = database.add_transaction(account_id, Transaction::default()).unwrap();

        database.transaction_mut(id).unwrap().counterparty = "Renamed".to_string();

        assert_eq!(database.transaction(id).unwrap().counterparty, "Renamed");
        assert!(database.transaction_mut(999_999).is_none());
    }
}
