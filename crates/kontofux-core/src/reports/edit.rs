/* edit.rs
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

// The only way categories, rules, budgets and report settings change: validating
// `Database` mutators. Each checks everything first and changes nothing on
// error.

use std::collections::HashSet;

use super::builtin::builtin_rules;
use super::model::{
    Budget, BudgetLimit, BuiltinCategory, CategoryColor, CategoryRole, CategoryRule, ManualRecurring, OtherAccount,
    OtherAccountKind, PayeeKey, PayerKey, PeriodMode, PeriodOwner, RecurringDecision, RecurringOverride,
    RejectedContinuation, RuleCondition, SalaryChoice, ScopePeriod, SeriesKey, TransferMark,
};
use super::recurring::same_series;
use super::salary::MAX_REJECTED_PAYERS;
use super::text::{is_valid_creditor_id, normalize_identifier, normalize_text};
use super::{
    MAX_BUDGETS, MAX_BUDGET_LIMITS, MAX_CATEGORIES, MAX_CATEGORY_NAME_CHARS, MAX_CONDITIONS, MAX_MANDATE_CHARS,
    MAX_MANUAL_RECURRING, MAX_OTHER_ACCOUNTS, MAX_OTHER_ACCOUNT_NAME_CHARS, MAX_RECURRING_OVERRIDES,
    MAX_REJECTED_CONTINUATIONS, MAX_REJECTED_TRANSFERS, MAX_RULES, MAX_RULE_TEXT_CHARS, MIN_RULE_TEXT_CHARS,
};
use crate::database::allocate_id;
use crate::sepa::{normalize_iban, validate_any_iban};
use crate::{Category, Database, Date, Money};

/// Why a change to categories, rules or report settings was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportDataError {
    UnknownCategory,
    UnknownRule,
    UnknownTransaction,
    UnknownBuiltinRule,
    UnknownBudget,
    /// Empty or only white space, and no built-in name to fall back on.
    NameEmpty,
    NameTooLong,
    /// Holds control characters.
    NameInvalid,
    /// Another category with the same parent has this name.
    NameTaken,
    /// Only top-level categories have children (at most two levels).
    TooDeep,
    /// A child category has its parent's role; only a top-level
    /// category's role can be changed.
    NotTopLevel,
    TooManyCategories,
    TooManyRules,
    NoConditions,
    TooManyConditions,
    /// Every condition is a direction, amount or account.
    NoIdentifyingCondition,
    /// The condition at `index` is invalid.
    Condition {
        index: usize,
        problem: ConditionError,
    },
    /// Transactions can't be moved to the category being deleted or one
    /// of its children.
    InvalidReassignment,
    /// A fixed period start day outside 1 to 28.
    InvalidPeriodDay,
    /// A payer key isn't one `PayerKey::new` makes.
    InvalidPayer,
    TooManyRejectedPayers,
    TooManyBudgets,
    /// A budget's amount changed more often than it has periods.
    TooManyBudgetLimits,
    /// A budget amount must be above zero.
    InvalidBudgetAmount,
    /// Budgets are for categories that count as spending.
    NotSpendingCategory,
    /// A recurring payment's key isn't one `Analysis` makes.
    InvalidSeries,
    TooManyRecurringOverrides,
    /// No recurring payment marked by hand has this key.
    UnknownSeries,
    TooManyManualRecurring,
    UnknownAccount,
    UnknownGroup,
    /// No account outside Kontofux has this id.
    UnknownOtherAccount,
    /// Not a valid IBAN.
    InvalidIban,
    /// An account in Kontofux or another account outside it has this IBAN.
    IbanTaken,
    TooManyOtherAccounts,
    /// A payee key isn't one `Analysis::transfer_suggestions` makes.
    InvalidPayee,
    TooManyRejectedTransfers,
}

/// What is wrong with one [`RuleCondition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionError {
    /// Fewer than two letters or digits.
    TextTooShort,
    TextTooLong,
    InvalidIban,
    InvalidCreditorId,
    InvalidMandate,
    InvalidTransactionCode,
    /// Negative, in two currencies, or minimum above maximum.
    InvalidAmountRange,
    UnknownAccount,
}

impl std::fmt::Display for ReportDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReportDataError::UnknownCategory => f.write_str("no such category"),
            ReportDataError::UnknownRule => f.write_str("no such rule"),
            ReportDataError::UnknownTransaction => f.write_str("no such transaction"),
            ReportDataError::UnknownBuiltinRule => f.write_str("no such built-in rule"),
            ReportDataError::UnknownBudget => f.write_str("no such budget"),
            ReportDataError::NameEmpty => f.write_str("the name is empty"),
            ReportDataError::NameTooLong => f.write_str("the name is too long"),
            ReportDataError::NameInvalid => f.write_str("the name holds control characters"),
            ReportDataError::NameTaken => f.write_str("another category there has this name"),
            ReportDataError::TooDeep => f.write_str("only top-level categories have subcategories"),
            ReportDataError::NotTopLevel => f.write_str("a subcategory has its parent's role"),
            ReportDataError::TooManyCategories => f.write_str("too many categories"),
            ReportDataError::TooManyRules => f.write_str("too many rules"),
            ReportDataError::NoConditions => f.write_str("the rule has no condition"),
            ReportDataError::TooManyConditions => f.write_str("the rule has too many conditions"),
            ReportDataError::NoIdentifyingCondition => {
                f.write_str("the rule needs a counterparty, text, code or identifier condition")
            }
            ReportDataError::Condition { index, problem } => write!(f, "condition {}: {problem}", index + 1),
            ReportDataError::InvalidReassignment => f.write_str("transactions can't move to a deleted category"),
            ReportDataError::InvalidPeriodDay => f.write_str("the period start day must be 1 to 28"),
            ReportDataError::InvalidPayer => f.write_str("not a valid payer"),
            ReportDataError::TooManyRejectedPayers => f.write_str("too many payers rejected as salary"),
            ReportDataError::TooManyBudgets => f.write_str("too many budgets"),
            ReportDataError::TooManyBudgetLimits => f.write_str("the budget's amount changed too often"),
            ReportDataError::InvalidBudgetAmount => f.write_str("a budget must be above zero"),
            ReportDataError::NotSpendingCategory => f.write_str("budgets are for spending categories"),
            ReportDataError::InvalidSeries => f.write_str("not a valid recurring payment"),
            ReportDataError::TooManyRecurringOverrides => f.write_str("too many decisions about recurring payments"),
            ReportDataError::UnknownSeries => f.write_str("no such recurring payment marked by hand"),
            ReportDataError::TooManyManualRecurring => f.write_str("too many recurring payments marked by hand"),
            ReportDataError::UnknownAccount => f.write_str("no such account"),
            ReportDataError::UnknownGroup => f.write_str("no such account group"),
            ReportDataError::UnknownOtherAccount => f.write_str("no such account outside Kontofux"),
            ReportDataError::InvalidIban => f.write_str("not a valid IBAN"),
            ReportDataError::IbanTaken => f.write_str("another account has this IBAN"),
            ReportDataError::TooManyOtherAccounts => f.write_str("too many accounts outside Kontofux"),
            ReportDataError::InvalidPayee => f.write_str("not a valid payee"),
            ReportDataError::TooManyRejectedTransfers => f.write_str("too many payees rejected as own accounts"),
        }
    }
}

impl std::fmt::Display for ConditionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ConditionError::TextTooShort => "the text is too short",
            ConditionError::TextTooLong => "the text is too long",
            ConditionError::InvalidIban => "not a valid IBAN",
            ConditionError::InvalidCreditorId => "not a valid creditor identifier",
            ConditionError::InvalidMandate => "not a valid mandate reference",
            ConditionError::InvalidTransactionCode => "not a valid transaction code",
            ConditionError::InvalidAmountRange => "not a valid amount range",
            ConditionError::UnknownAccount => "no such account",
        })
    }
}

impl std::error::Error for ReportDataError {}

/// Where a new category goes. A child gets its parent's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryPlacement {
    TopLevel(CategoryRole),
    /// Under this top-level category.
    Child(u64),
}

/// What deleting a category takes with it (see
/// [`Database::delete_category`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CategoryDeletion {
    /// The category and its children.
    pub categories: usize,
    /// Transactions the user had put into them, which move elsewhere.
    pub transactions: usize,
    /// Rules that put transactions into them, which are removed.
    pub rules: usize,
    /// Budgets of them, which are removed.
    pub budgets: usize,
}

impl Database {
    /// The categories, top-level ones and children in the order they were
    /// added.
    pub fn categories(&self) -> &[Category] {
        &self.categories
    }

    pub fn category(&self, id: u64) -> Option<&Category> {
        self.categories.iter().find(|category| category.id == id)
    }

    /// The user's rules, in the order they were added.
    pub fn category_rules(&self) -> &[CategoryRule] {
        &self.category_rules
    }

    pub fn report_settings(&self) -> &super::ReportSettings {
        &self.report_settings
    }

    /// Adds a category named `name` (trimmed) and returns its id. Names
    /// are unique among siblings, ignoring case.
    pub fn add_category(
        &mut self,
        placement: CategoryPlacement,
        name: &str,
        color: CategoryColor,
    ) -> Result<u64, ReportDataError> {
        if self.categories.len() >= MAX_CATEGORIES {
            return Err(ReportDataError::TooManyCategories);
        }
        let (parent_id, role) = match placement {
            CategoryPlacement::TopLevel(role) => (None, role),
            CategoryPlacement::Child(parent_id) => {
                let parent = self.category(parent_id).ok_or(ReportDataError::UnknownCategory)?;
                if parent.parent_id.is_some() {
                    return Err(ReportDataError::TooDeep);
                }
                (Some(parent_id), parent.role)
            }
        };
        let name = self.checked_name(Some(name), None, parent_id, None)?;
        let id = allocate_id(&mut self.next_ids.category, self.categories.iter().map(|c| c.id));
        self.categories.push(Category { id, parent_id, builtin: None, name, role, color });
        Ok(id)
    }

    /// Renames and recolours a category. `name: None` goes back to the
    /// built-in name, for a default category.
    pub fn update_category(
        &mut self,
        id: u64,
        name: Option<&str>,
        color: CategoryColor,
    ) -> Result<(), ReportDataError> {
        let category = self.category(id).ok_or(ReportDataError::UnknownCategory)?;
        let name = self.checked_name(name, category.builtin, category.parent_id, Some(id))?;
        let category = self.category_mut(id).ok_or(ReportDataError::UnknownCategory)?;
        category.name = name;
        category.color = color;
        Ok(())
    }

    /// Sets a top-level category's role, and its children's.
    pub fn set_category_role(&mut self, id: u64, role: CategoryRole) -> Result<(), ReportDataError> {
        let category = self.category(id).ok_or(ReportDataError::UnknownCategory)?;
        if category.parent_id.is_some() {
            return Err(ReportDataError::NotTopLevel);
        }
        for category in &mut self.categories {
            if category.id == id || category.parent_id == Some(id) {
                category.role = role;
            }
        }
        Ok(())
    }

    /// What [`Self::delete_category`] would take with it; `None` for an
    /// unknown category.
    pub fn category_deletion(&self, id: u64) -> Option<CategoryDeletion> {
        self.category(id)?;
        let deleted = self.category_and_children(id);
        Some(CategoryDeletion {
            categories: deleted.len(),
            transactions: self
                .transactions
                .iter()
                .filter(|tx| tx.category_id.is_some_and(|c| deleted.contains(&c)))
                .count(),
            rules: self.category_rules.iter().filter(|rule| deleted.contains(&rule.category_id)).count(),
            budgets: self.budgets.iter().filter(|budget| deleted.contains(&budget.category_id)).count(),
        })
    }

    /// Deletes a category and its children. Transactions the user had put
    /// into them move to `reassign_to`, else to the deleted category's
    /// parent, else back to automatic; rules into them and their budgets
    /// are removed. Built-in rules into them stop applying.
    pub fn delete_category(&mut self, id: u64, reassign_to: Option<u64>) -> Result<CategoryDeletion, ReportDataError> {
        let deletion = self.category_deletion(id).ok_or(ReportDataError::UnknownCategory)?;
        let deleted = self.category_and_children(id);
        if let Some(target) = reassign_to {
            if deleted.contains(&target) {
                return Err(ReportDataError::InvalidReassignment);
            }
            self.category(target).ok_or(ReportDataError::UnknownCategory)?;
        }
        let target = reassign_to.or(self.category(id).and_then(|category| category.parent_id));
        for tx in self.transactions.filter_mut(|tx| tx.category_id.is_some_and(|c| deleted.contains(&c))) {
            tx.category_id = target;
        }
        self.category_rules.retain(|rule| !deleted.contains(&rule.category_id));
        self.budgets.retain(|budget| !deleted.contains(&budget.category_id));
        self.categories.retain(|category| !deleted.contains(&category.id));
        Ok(deletion)
    }

    /// Records the user's choice of category for a transaction; `None`
    /// leaves it to the rules again.
    pub fn set_transaction_category(&mut self, tx_id: u64, category_id: Option<u64>) -> Result<(), ReportDataError> {
        if let Some(category_id) = category_id {
            self.category(category_id).ok_or(ReportDataError::UnknownCategory)?;
        }
        let tx = self.transaction_mut(tx_id).ok_or(ReportDataError::UnknownTransaction)?;
        tx.category_id = category_id;
        Ok(())
    }

    /// [`Self::set_transaction_category`] for every transaction in `ids`
    /// (a batch edit), in one pass; unknown ids are ignored. Returns how
    /// many transactions changed.
    pub fn set_transactions_category(
        &mut self,
        ids: &HashSet<u64>,
        category_id: Option<u64>,
    ) -> Result<usize, ReportDataError> {
        if let Some(category_id) = category_id {
            self.category(category_id).ok_or(ReportDataError::UnknownCategory)?;
        }
        let mut changed = 0;
        for tx in self.transactions.filter_mut(|tx| ids.contains(&tx.id) && tx.category_id != category_id) {
            tx.category_id = category_id;
            changed += 1;
        }
        Ok(changed)
    }

    /// Adds `rule` (its id is ignored) with its conditions normalised and
    /// returns the new id.
    pub fn add_rule(&mut self, rule: CategoryRule) -> Result<u64, ReportDataError> {
        if self.category_rules.len() >= MAX_RULES {
            return Err(ReportDataError::TooManyRules);
        }
        let conditions = self.checked_rule(&rule)?;
        let id = allocate_id(&mut self.next_ids.rule, self.category_rules.iter().map(|r| r.id));
        self.category_rules.push(CategoryRule { id, conditions, ..rule });
        Ok(id)
    }

    /// Replaces the rule with `rule.id`, conditions normalised.
    pub fn update_rule(&mut self, rule: CategoryRule) -> Result<(), ReportDataError> {
        let conditions = self.checked_rule(&rule)?;
        let stored = self.category_rules.iter_mut().find(|r| r.id == rule.id).ok_or(ReportDataError::UnknownRule)?;
        *stored = CategoryRule { conditions, ..rule };
        Ok(())
    }

    /// Removes the rule with `id`; whether there was one.
    pub fn remove_rule(&mut self, id: u64) -> bool {
        let before = self.category_rules.len();
        self.category_rules.retain(|rule| rule.id != id);
        self.category_rules.len() != before
    }

    /// Sets the report cycle of all accounts (which groups and accounts
    /// without their own follow).
    pub fn set_period_mode(&mut self, mode: PeriodMode) -> Result<(), ReportDataError> {
        check_period_mode(mode)?;
        self.report_settings.period = mode;
        Ok(())
    }

    /// Gives a group or an account its own report cycle, or (`None`) lets
    /// it follow its group's or all accounts' again.
    pub fn set_scope_period_mode(
        &mut self,
        owner: PeriodOwner,
        mode: Option<PeriodMode>,
    ) -> Result<(), ReportDataError> {
        if !self.period_owner_exists(owner) {
            return Err(match owner {
                PeriodOwner::Group(_) => ReportDataError::UnknownGroup,
                PeriodOwner::Account(_) => ReportDataError::UnknownAccount,
            });
        }
        let periods = &mut self.report_settings.scope_periods;
        match mode {
            Some(mode) => {
                check_period_mode(mode)?;
                match periods.iter_mut().find(|period| period.owner == owner) {
                    Some(period) => period.mode = mode,
                    None => periods.push(ScopePeriod { owner, mode }),
                }
            }
            None => periods.retain(|period| period.owner != owner),
        }
        Ok(())
    }

    /// Sets which income anchors salary periods. Every key must be one
    /// [`PayerKey::new`] makes (as `Analysis` lists them); rejected keys
    /// are kept once each, at most [`MAX_REJECTED_PAYERS`].
    pub fn set_salary_choice(&mut self, choice: SalaryChoice) -> Result<(), ReportDataError> {
        let choice = match choice {
            SalaryChoice::Confirmed(key) => {
                if !key.is_canonical() {
                    return Err(ReportDataError::InvalidPayer);
                }
                SalaryChoice::Confirmed(key)
            }
            SalaryChoice::Automatic { rejected } => {
                let mut unique: Vec<PayerKey> = Vec::with_capacity(rejected.len().min(MAX_REJECTED_PAYERS));
                for key in rejected {
                    if !key.is_canonical() {
                        return Err(ReportDataError::InvalidPayer);
                    }
                    if !unique.contains(&key) {
                        if unique.len() == MAX_REJECTED_PAYERS {
                            return Err(ReportDataError::TooManyRejectedPayers);
                        }
                        unique.push(key);
                    }
                }
                SalaryChoice::Automatic { rejected: unique }
            }
        };
        self.report_settings.salary = choice;
        Ok(())
    }

    /// Switches the built-in rule with `id` on or off.
    pub fn set_builtin_rule_enabled(&mut self, id: &str, enabled: bool) -> Result<(), ReportDataError> {
        if !builtin_rules().iter().any(|rule| rule.id == id) {
            return Err(ReportDataError::UnknownBuiltinRule);
        }
        // Linear, not a binary search: a file's list needn't be sorted.
        let disabled = &mut self.report_settings.disabled_builtin_rules;
        if enabled {
            disabled.retain(|d| d != id);
        } else if !disabled.iter().any(|d| d == id) {
            let index = disabled.partition_point(|d| d.as_str() < id);
            disabled.insert(index, id.to_string());
        }
        Ok(())
    }

    /// The budgets, in the order they were added.
    pub fn budgets(&self) -> &[Budget] {
        &self.budgets
    }

    /// The budget of category `category_id`, if it has one.
    pub fn budget_for(&self, category_id: u64) -> Option<&Budget> {
        self.budgets.iter().find(|budget| budget.category_id == category_id)
    }

    /// Sets the budget of category `category_id` (which must count as
    /// spending) to `amount` per period from `from` on, the start of the
    /// period it is set in, and whether what is left carries over. Creates
    /// the budget, or changes its amount for periods ending on or after
    /// `from` (an amount set for later periods is replaced), keeping
    /// earlier periods as they were. Returns the budget's id.
    pub fn set_budget(
        &mut self,
        category_id: u64,
        amount: Money,
        from: Date,
        rollover: bool,
    ) -> Result<u64, ReportDataError> {
        let category = self.category(category_id).ok_or(ReportDataError::UnknownCategory)?;
        if category.role != CategoryRole::Spending {
            return Err(ReportDataError::NotSpendingCategory);
        }
        if amount.minor() <= 0 {
            return Err(ReportDataError::InvalidBudgetAmount);
        }
        let limit = BudgetLimit { from, amount };
        let Some(budget) = self.budgets.iter_mut().find(|budget| budget.category_id == category_id) else {
            if self.budgets.len() >= MAX_BUDGETS {
                return Err(ReportDataError::TooManyBudgets);
            }
            let id = allocate_id(&mut self.next_ids.budget, self.budgets.iter().map(|b| b.id));
            self.budgets.push(Budget { id, category_id, limits: vec![limit], rollover });
            return Ok(id);
        };
        let mut limits: Vec<BudgetLimit> = budget.limits.iter().copied().filter(|l| l.from < from).collect();
        limits.sort_by_key(|l| l.from);
        // The same amount as before needs no new limit.
        if limits.last().map(|l| l.amount) != Some(amount) {
            limits.push(limit);
        }
        if limits.len() > MAX_BUDGET_LIMITS {
            return Err(ReportDataError::TooManyBudgetLimits);
        }
        budget.limits = limits;
        budget.rollover = rollover;
        Ok(budget.id)
    }

    /// Removes the budget with `id`; whether there was one.
    pub fn remove_budget(&mut self, id: u64) -> bool {
        let before = self.budgets.len();
        self.budgets.retain(|budget| budget.id != id);
        self.budgets.len() != before
    }

    /// What the user said about recurring payments.
    pub fn recurring_overrides(&self) -> &[RecurringOverride] {
        &self.report_settings.recurring
    }

    /// Records `decision` about the recurring payment `key` (as
    /// `Analysis` lists it), replacing an earlier one with the same key;
    /// `None` forgets it.
    pub fn set_recurring_override(
        &mut self,
        key: SeriesKey,
        decision: Option<RecurringDecision>,
    ) -> Result<(), ReportDataError> {
        if !is_canonical_series(&key) {
            return Err(ReportDataError::InvalidSeries);
        }
        let overrides = &mut self.report_settings.recurring;
        let existing = overrides.iter().position(|o| o.key == key);
        match (decision, existing) {
            (Some(decision), Some(index)) => overrides[index].decision = decision,
            (Some(decision), None) => {
                if overrides.len() >= MAX_RECURRING_OVERRIDES {
                    return Err(ReportDataError::TooManyRecurringOverrides);
                }
                overrides.push(RecurringOverride { key, decision });
            }
            (None, Some(index)) => {
                overrides.remove(index);
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// Marks a recurring payment by hand, or (`previous`: its key as
    /// stored) changes one marked before. It replaces any other marked for
    /// the same series (payee, direction, currency, an amount within 15 %
    /// or two currency units), but not one it continues or one that itself
    /// continues another, and takes back decisions that it isn't recurring or
    /// has ended. Of its earlier keys, the latest
    /// [`ManualRecurring::MAX_EARLIER`] are kept.
    pub fn set_manual_recurring(
        &mut self,
        previous: Option<&SeriesKey>,
        mut series: ManualRecurring,
    ) -> Result<(), ReportDataError> {
        if !is_canonical_series(&series.key) {
            return Err(ReportDataError::InvalidSeries);
        }
        let settings = &mut self.report_settings;
        if let Some(previous) = previous {
            if !settings.manual_recurring.iter().any(|manual| manual.key == *previous) {
                return Err(ReportDataError::UnknownSeries);
            }
        }
        let replaced = |manual: &ManualRecurring| {
            let continued = series.earlier.iter().any(|earlier| same_series(&manual.key, &earlier.key));
            let another = !manual.earlier.is_empty() || continued;
            Some(&manual.key) == previous
                || manual.key == series.key
                || (same_series(&manual.key, &series.key) && !another)
        };
        let kept = settings.manual_recurring.iter().filter(|manual| !replaced(manual)).count();
        if kept >= MAX_MANUAL_RECURRING {
            return Err(ReportDataError::TooManyManualRecurring);
        }
        settings.manual_recurring.retain(|manual| !replaced(manual));
        settings.recurring.retain(|decided| !same_series(&decided.key, &series.key));
        series.earlier.sort_by_key(|earlier| earlier.until);
        series.earlier.drain(..series.earlier.len().saturating_sub(ManualRecurring::MAX_EARLIER));
        settings.manual_recurring.push(series);
        Ok(())
    }

    /// Removes the recurring payment marked by hand with `key`; whether
    /// there was one. Detection treats its payments as before.
    pub fn remove_manual_recurring(&mut self, key: &SeriesKey) -> bool {
        let manual = &mut self.report_settings.manual_recurring;
        let before = manual.len();
        manual.retain(|series| series.key != *key);
        manual.len() != before
    }

    /// Records that the payment `transaction` doesn't continue the recurring
    /// payment `key`, so that it isn't suggested for it again. The oldest
    /// such decision goes when there are too many.
    pub fn reject_continuation(&mut self, key: SeriesKey, transaction: u64) -> Result<(), ReportDataError> {
        if !is_canonical_series(&key) {
            return Err(ReportDataError::InvalidSeries);
        }
        if self.transaction(transaction).is_none() {
            return Err(ReportDataError::UnknownTransaction);
        }
        let list = &mut self.report_settings.rejected_continuations;
        let rejected = RejectedContinuation { key, transaction };
        if !list.contains(&rejected) {
            list.push(rejected);
            list.drain(..list.len().saturating_sub(MAX_REJECTED_CONTINUATIONS));
        }
        Ok(())
    }

    /// The user's own accounts outside Kontofux, in the order added.
    pub fn other_accounts(&self) -> &[OtherAccount] {
        &self.report_settings.other_accounts
    }

    /// Adds one of the user's accounts outside Kontofux (`iban` is
    /// normalised) and returns its id: money to or from its IBAN then
    /// moves between the user's accounts.
    pub fn add_other_account(
        &mut self,
        name: &str,
        iban: &str,
        kind: OtherAccountKind,
    ) -> Result<u64, ReportDataError> {
        if self.report_settings.other_accounts.len() >= MAX_OTHER_ACCOUNTS {
            return Err(ReportDataError::TooManyOtherAccounts);
        }
        let (name, iban) = self.checked_other_account(name, iban, None)?;
        let others = &self.report_settings.other_accounts;
        let id = allocate_id(&mut self.next_ids.other_account, others.iter().map(|other| other.id));
        self.report_settings.other_accounts.push(OtherAccount { id, name, iban, kind });
        Ok(id)
    }

    /// Changes the account outside Kontofux with `id`.
    pub fn update_other_account(
        &mut self,
        id: u64,
        name: &str,
        iban: &str,
        kind: OtherAccountKind,
    ) -> Result<(), ReportDataError> {
        let (name, iban) = self.checked_other_account(name, iban, Some(id))?;
        let other = self
            .report_settings
            .other_accounts
            .iter_mut()
            .find(|other| other.id == id)
            .ok_or(ReportDataError::UnknownOtherAccount)?;
        *other = OtherAccount { id, name, iban, kind };
        Ok(())
    }

    /// Removes the account outside Kontofux with `id`; whether there was
    /// one. Transfers to it count by their category again.
    pub fn remove_other_account(&mut self, id: u64) -> bool {
        let others = &mut self.report_settings.other_accounts;
        let before = others.len();
        others.retain(|other| other.id != id);
        others.len() != before
    }

    /// Whether `iban` belongs to one of the user's accounts, in Kontofux
    /// (also through a bank link) or outside it.
    pub fn is_own_iban(&self, iban: &str) -> bool {
        let iban = normalize_iban(iban);
        !iban.is_empty()
            && (self.tracked_ibans().any(|own| own == iban)
                || self.report_settings.other_accounts.iter().any(|other| normalize_iban(&other.iban) == iban))
    }

    /// Records the user's decision whether the transactions `ids` moved
    /// money between their own accounts (`None`: leave it to detection);
    /// how many changed. Unknown ids are skipped.
    pub fn set_transfer_marks(&mut self, ids: &HashSet<u64>, mark: Option<TransferMark>) -> usize {
        let mut changed = 0;
        for tx in self.transactions.filter_mut(|tx| ids.contains(&tx.id) && tx.transfer != mark) {
            tx.transfer = mark;
            changed += 1;
        }
        // "Not a Transfer" keeps a transaction from being a depot's payment.
        if changed > 0 {
            self.match_depot_payments();
        }
        changed
    }

    /// Records that payee `key` (as `Analysis::transfer_suggestions` names
    /// it) isn't one of the user's accounts, so it is never suggested
    /// again; `rejected: false` takes that back.
    pub fn set_transfer_rejected(&mut self, key: PayeeKey, rejected: bool) -> Result<(), ReportDataError> {
        let valid = match &key {
            PayeeKey::Iban(iban) => validate_any_iban(iban).is_ok_and(|valid| valid == *iban),
            PayeeKey::Name(name) => !name.is_empty() && name.len() <= super::MAX_PAYER_NAME_LEN,
            PayeeKey::Mandate { .. } => false,
        };
        if !valid {
            return Err(ReportDataError::InvalidPayee);
        }
        let list = &mut self.report_settings.rejected_transfers;
        let existing = list.iter().position(|known| *known == key);
        match (rejected, existing) {
            (true, None) => {
                if list.len() >= MAX_REJECTED_TRANSFERS {
                    return Err(ReportDataError::TooManyRejectedTransfers);
                }
                list.push(key);
            }
            (false, Some(index)) => {
                list.remove(index);
            }
            _ => {}
        }
        Ok(())
    }

    /// The normalised IBANs of the accounts in Kontofux and their bank
    /// links.
    fn tracked_ibans(&self) -> impl Iterator<Item = String> + '_ {
        let accounts = self.accounts().filter_map(|account| account.iban.as_deref());
        let links = self.account_links.iter().filter_map(|link| link.iban.as_deref());
        accounts.chain(links).map(normalize_iban).filter(|iban| !iban.is_empty())
    }

    /// An account outside Kontofux's name (trimmed) and IBAN (normalised),
    /// after checking them; `except` is the account being changed.
    fn checked_other_account(
        &self,
        name: &str,
        iban: &str,
        except: Option<u64>,
    ) -> Result<(String, String), ReportDataError> {
        if let Some(id) = except {
            if !self.report_settings.other_accounts.iter().any(|other| other.id == id) {
                return Err(ReportDataError::UnknownOtherAccount);
            }
        }
        let name = name.trim();
        if name.is_empty() {
            return Err(ReportDataError::NameEmpty);
        }
        if name.chars().count() > MAX_OTHER_ACCOUNT_NAME_CHARS {
            return Err(ReportDataError::NameTooLong);
        }
        if name.chars().any(char::is_control) {
            return Err(ReportDataError::NameInvalid);
        }
        let iban = validate_any_iban(iban).map_err(|_| ReportDataError::InvalidIban)?;
        let taken = self.tracked_ibans().any(|own| own == iban)
            || self
                .report_settings
                .other_accounts
                .iter()
                .any(|other| Some(other.id) != except && normalize_iban(&other.iban) == iban);
        if taken {
            return Err(ReportDataError::IbanTaken);
        }
        Ok((name.to_string(), iban))
    }

    fn category_mut(&mut self, id: u64) -> Option<&mut Category> {
        self.categories.iter_mut().find(|category| category.id == id)
    }

    /// `id` and, for a top-level category, its children.
    fn category_and_children(&self, id: u64) -> HashSet<u64> {
        self.categories.iter().filter(|c| c.id == id || c.parent_id == Some(id)).map(|c| c.id).collect()
    }

    /// The name to store for a category under `parent_id`: `name` trimmed,
    /// or `None` (the built-in name) if `name` is `None` and there is a
    /// `builtin` key. The name it shows must differ from every sibling's
    /// but `except`'s, ignoring case. (Core can't see translations, so it
    /// compares built-in names in English.)
    fn checked_name(
        &self,
        name: Option<&str>,
        builtin: Option<BuiltinCategory>,
        parent_id: Option<u64>,
        except: Option<u64>,
    ) -> Result<Option<String>, ReportDataError> {
        let (stored, shown) = match (name.map(str::trim), builtin) {
            (Some(name), _) => {
                if name.is_empty() {
                    return Err(ReportDataError::NameEmpty);
                }
                if name.chars().count() > MAX_CATEGORY_NAME_CHARS {
                    return Err(ReportDataError::NameTooLong);
                }
                if name.chars().any(char::is_control) {
                    return Err(ReportDataError::NameInvalid);
                }
                (Some(name.to_string()), name)
            }
            (None, Some(key)) => (None, key.label()),
            (None, None) => return Err(ReportDataError::NameEmpty),
        };
        let shown = shown.to_lowercase();
        let taken = self.categories.iter().any(|c| {
            c.parent_id == parent_id && Some(c.id) != except && shown_name(c).is_some_and(|n| n.to_lowercase() == shown)
        });
        if taken {
            return Err(ReportDataError::NameTaken);
        }
        Ok(stored)
    }

    /// A rule's conditions, normalised, after checking the rule.
    fn checked_rule(&self, rule: &CategoryRule) -> Result<Vec<RuleCondition>, ReportDataError> {
        self.category(rule.category_id).ok_or(ReportDataError::UnknownCategory)?;
        if rule.conditions.is_empty() {
            return Err(ReportDataError::NoConditions);
        }
        if rule.conditions.len() > MAX_CONDITIONS {
            return Err(ReportDataError::TooManyConditions);
        }
        if !rule.conditions.iter().any(RuleCondition::is_identifying) {
            return Err(ReportDataError::NoIdentifyingCondition);
        }
        rule.conditions
            .iter()
            .enumerate()
            .map(|(index, condition)| {
                checked_condition(condition, |id| self.account(id).is_some())
                    .map_err(|problem| ReportDataError::Condition { index, problem })
            })
            .collect()
    }
}

/// The name a category shows, in English for an unrenamed default one.
fn shown_name(category: &Category) -> Option<&str> {
    category.name.as_deref().or(category.builtin.map(BuiltinCategory::label))
}

/// `condition` normalised (identifiers upper case without spaces, texts
/// trimmed), or what is wrong with it.
fn checked_condition(
    condition: &RuleCondition,
    account_exists: impl Fn(u64) -> bool,
) -> Result<RuleCondition, ConditionError> {
    let text = |text: &str| {
        let text = text.trim();
        let normalized = normalize_text(text).chars().count();
        if normalized < MIN_RULE_TEXT_CHARS {
            Err(ConditionError::TextTooShort)
        } else if normalized > MAX_RULE_TEXT_CHARS || text.chars().count() > MAX_RULE_TEXT_CHARS {
            Err(ConditionError::TextTooLong)
        } else {
            Ok(text.to_string())
        }
    };
    Ok(match condition {
        RuleCondition::CounterpartyIban(iban) => {
            RuleCondition::CounterpartyIban(validate_any_iban(iban).map_err(|_| ConditionError::InvalidIban)?)
        }
        RuleCondition::CreditorId(id) => {
            let id = normalize_identifier(id);
            if !is_valid_creditor_id(&id) {
                return Err(ConditionError::InvalidCreditorId);
            }
            RuleCondition::CreditorId(id)
        }
        RuleCondition::MandateReference(mandate) => {
            let mandate = normalize_identifier(mandate);
            if !is_valid_mandate(&mandate) {
                return Err(ConditionError::InvalidMandate);
            }
            RuleCondition::MandateReference(mandate)
        }
        RuleCondition::TransactionCode(code) => {
            let code = normalize_identifier(code);
            if code.is_empty() || code.len() > 10 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(ConditionError::InvalidTransactionCode);
            }
            RuleCondition::TransactionCode(code)
        }
        RuleCondition::CounterpartyIs(name) => RuleCondition::CounterpartyIs(text(name)?),
        RuleCondition::CounterpartyContains(needle) => RuleCondition::CounterpartyContains(text(needle)?),
        RuleCondition::PurposeContains(needle) => RuleCondition::PurposeContains(text(needle)?),
        RuleCondition::TextContains(needle) => RuleCondition::TextContains(text(needle)?),
        RuleCondition::Direction(direction) => RuleCondition::Direction(*direction),
        RuleCondition::AmountBetween { min, max } => {
            if min.currency() != max.currency() || min.is_negative() || min.minor() > max.minor() {
                return Err(ConditionError::InvalidAmountRange);
            }
            RuleCondition::AmountBetween { min: *min, max: *max }
        }
        RuleCondition::Account(id) => {
            if !account_exists(*id) {
                return Err(ConditionError::UnknownAccount);
            }
            RuleCondition::Account(*id)
        }
    })
}

/// Refuses a fixed start day outside 1 to 28.
fn check_period_mode(mode: PeriodMode) -> Result<(), ReportDataError> {
    match mode {
        PeriodMode::FixedDay(day) if !(1..=28).contains(&day) => Err(ReportDataError::InvalidPeriodDay),
        _ => Ok(()),
    }
}

/// Whether `key` is one `reports::recurring` makes: normalised, valid
/// identifiers and a positive amount.
fn is_canonical_series(key: &SeriesKey) -> bool {
    let payee_ok = match &key.payee {
        PayeeKey::Mandate { creditor_id, mandate } => {
            normalize_identifier(creditor_id) == *creditor_id
                && is_valid_creditor_id(creditor_id)
                && normalize_identifier(mandate) == *mandate
                && is_valid_mandate(mandate)
        }
        PayeeKey::Iban(iban) => validate_any_iban(iban).ok().as_deref() == Some(iban.as_str()),
        PayeeKey::Name(name) => !name.is_empty() && super::salary::name_key(name) == *name,
    };
    payee_ok && key.amount.minor() > 0
}

/// Whether `mandate`, a normalised identifier, is a SEPA mandate
/// reference: up to 35 characters of the SEPA character set.
pub(crate) fn is_valid_mandate(mandate: &str) -> bool {
    !mandate.is_empty()
        && mandate.chars().count() <= MAX_MANDATE_CHARS
        && mandate.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-?:().,'+".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{BuiltinCategory, Direction};
    use crate::{AccountType, Currency, Money, Transaction};

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn key(database: &Database, key: BuiltinCategory) -> u64 {
        database.categories().iter().find(|c| c.builtin == Some(key)).unwrap().id
    }

    fn rule(category_id: u64, conditions: Vec<RuleCondition>) -> CategoryRule {
        CategoryRule { id: 0, category_id, conditions, enabled: true }
    }

    fn with_transactions(categories: &[Option<u64>]) -> Database {
        let mut database = Database::empty();
        let account = database.add_account("A", "Giro".to_string(), AccountType::Checking, eur(0));
        for &category_id in categories {
            let tx = Transaction { category_id, ..Transaction::default() };
            database.add_transaction(account, tx).unwrap();
        }
        database
    }

    #[test]
    fn the_default_database_numbers_categories_after_the_defaults() {
        let mut database = Database::empty();
        let id = database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Pets", CategoryColor::Brown)
            .unwrap();
        assert_eq!(id, BuiltinCategory::ALL.len() as u64 + 1);
        database.delete_category(id, None).unwrap();
        let next = database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Pets", CategoryColor::Brown)
            .unwrap();
        assert!(next > id, "ids aren't reused");
    }

    #[test]
    fn children_get_their_parents_role_and_stay_two_levels_deep() {
        let mut database = Database::empty();
        let income = key(&database, BuiltinCategory::Income);
        let child =
            database.add_category(CategoryPlacement::Child(income), "  Side Job ", CategoryColor::Blue).unwrap();
        let added = database.category(child).unwrap();
        assert_eq!(
            (added.role, added.parent_id, added.name.as_deref()),
            (CategoryRole::Income, Some(income), Some("Side Job"))
        );

        let before = database.clone();
        assert_eq!(
            database.add_category(CategoryPlacement::Child(child), "Deeper", CategoryColor::Blue),
            Err(ReportDataError::TooDeep)
        );
        assert_eq!(
            database.add_category(CategoryPlacement::Child(999_999), "X", CategoryColor::Blue),
            Err(ReportDataError::UnknownCategory)
        );
        assert_eq!(database.set_category_role(child, CategoryRole::Spending), Err(ReportDataError::NotTopLevel));
        assert_eq!(database, before, "nothing changed");

        database.set_category_role(income, CategoryRole::Excluded).unwrap();
        assert!(database
            .categories()
            .iter()
            .filter(|c| c.id == income || c.parent_id == Some(income))
            .all(|c| c.role == CategoryRole::Excluded));
    }

    #[test]
    fn names_are_checked_and_unique_among_siblings() {
        let mut database = Database::empty();
        let housing = key(&database, BuiltinCategory::Housing);
        let rent = key(&database, BuiltinCategory::RentMortgage);
        let top = |name: &str| (CategoryPlacement::TopLevel(CategoryRole::Spending), name.to_string());
        let before = database.clone();
        for ((placement, name), expected) in [
            (top(""), ReportDataError::NameEmpty),
            (top("   "), ReportDataError::NameEmpty),
            (top(&"x".repeat(61)), ReportDataError::NameTooLong),
            (top("Tab\there"), ReportDataError::NameInvalid),
            (top("groceries"), ReportDataError::NameTaken),
            ((CategoryPlacement::Child(housing), " RENT & MORTGAGE ".to_string()), ReportDataError::NameTaken),
        ] {
            assert_eq!(database.add_category(placement, &name, CategoryColor::Blue), Err(expected), "{name:?}");
        }
        assert_eq!(database, before, "nothing changed");

        // The same name under another parent is fine; and so is a
        // category's own name in another case.
        database
            .add_category(
                CategoryPlacement::Child(key(&database, BuiltinCategory::Leisure)),
                "Rent & Mortgage",
                CategoryColor::Blue,
            )
            .unwrap();
        database.add_category(top(&"x".repeat(60)).0, &"x".repeat(60), CategoryColor::Blue).unwrap();
        database.update_category(rent, Some("rent & mortgage"), CategoryColor::Red).unwrap();
        assert_eq!(database.category(rent).unwrap().name.as_deref(), Some("rent & mortgage"));
        assert_eq!(
            database.update_category(rent, Some("Energy & Utilities"), CategoryColor::Red),
            Err(ReportDataError::NameTaken)
        );
    }

    #[test]
    fn a_default_category_can_go_back_to_its_builtin_name_and_a_custom_one_cannot() {
        let mut database = Database::empty();
        let salary = key(&database, BuiltinCategory::Salary);
        database.update_category(salary, Some("Wages"), CategoryColor::Teal).unwrap();
        database.update_category(salary, None, CategoryColor::Teal).unwrap();
        let category = database.category(salary).unwrap();
        assert_eq!((category.name.as_deref(), category.color), (None, CategoryColor::Teal));

        let pets = database
            .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Pets", CategoryColor::Brown)
            .unwrap();
        assert_eq!(database.update_category(pets, None, CategoryColor::Brown), Err(ReportDataError::NameEmpty));
        assert_eq!(
            database.update_category(999_999, None, CategoryColor::Brown),
            Err(ReportDataError::UnknownCategory)
        );
    }

    #[test]
    fn deleting_a_category_moves_choices_and_removes_rules() {
        let template = Database::empty();
        let (groceries, supermarket, drugstore, travel) = (
            key(&template, BuiltinCategory::Groceries),
            key(&template, BuiltinCategory::Supermarket),
            key(&template, BuiltinCategory::Drugstore),
            key(&template, BuiltinCategory::Travel),
        );
        let mut database = with_transactions(&[
            Some(supermarket),
            Some(supermarket),
            Some(drugstore),
            Some(groceries),
            Some(travel),
            None,
        ]);
        database.add_rule(rule(supermarket, vec![RuleCondition::CounterpartyContains("REWE".to_string())])).unwrap();
        database.add_rule(rule(travel, vec![RuleCondition::CounterpartyContains("Hotel".to_string())])).unwrap();
        let day = Date::new(2026, 3, 1).unwrap();
        database.set_budget(supermarket, eur(30_000), day, false).unwrap();
        database.set_budget(groceries, eur(50_000), day, false).unwrap();
        database.set_budget(travel, eur(10_000), day, false).unwrap();

        // A child: its choices go to the parent.
        let mut child = database.clone();
        let deletion = CategoryDeletion { categories: 1, transactions: 2, rules: 1, budgets: 1 };
        assert_eq!(child.category_deletion(supermarket), Some(deletion));
        assert_eq!(child.delete_category(supermarket, None), Ok(deletion));
        let categories: Vec<_> = child.transactions.iter().map(|tx| tx.category_id).collect();
        assert_eq!(
            categories,
            [Some(groceries), Some(groceries), Some(drugstore), Some(groceries), Some(travel), None]
        );
        assert_eq!(child.category_rules().len(), 1);
        assert_eq!(child.budgets().len(), 2);

        // A top-level one: with its children, to the chosen category.
        let deletion = CategoryDeletion { categories: 3, transactions: 4, rules: 1, budgets: 2 };
        assert_eq!(database.delete_category(groceries, Some(travel)), Ok(deletion));
        assert_eq!(database.budgets().iter().map(|b| b.category_id).collect::<Vec<_>>(), [travel]);
        assert!(database.transactions.iter().take(5).all(|tx| tx.category_id == Some(travel)));
        assert!(database.category(drugstore).is_none());

        // Without a target, to the parent; a top-level category's go back
        // to automatic.
        let leisure = key(&database, BuiltinCategory::Leisure);
        assert_eq!(database.delete_category(travel, None).map(|d| d.transactions), Ok(5));
        assert!(database.transactions.iter().take(5).all(|tx| tx.category_id == Some(leisure)));
        assert_eq!(database.delete_category(leisure, None).map(|d| d.transactions), Ok(5));
        assert!(database.transactions.iter().all(|tx| tx.category_id.is_none()));
    }

    #[test]
    fn deleting_refuses_moving_into_the_deleted_categories() {
        let mut database = Database::empty();
        let (groceries, drugstore) =
            (key(&database, BuiltinCategory::Groceries), key(&database, BuiltinCategory::Drugstore));
        let before = database.clone();
        assert_eq!(database.delete_category(groceries, Some(drugstore)), Err(ReportDataError::InvalidReassignment));
        assert_eq!(database.delete_category(groceries, Some(groceries)), Err(ReportDataError::InvalidReassignment));
        assert_eq!(database.delete_category(groceries, Some(999_999)), Err(ReportDataError::UnknownCategory));
        assert_eq!(database.delete_category(999_999, None), Err(ReportDataError::UnknownCategory));
        assert_eq!(database, before);
    }

    #[test]
    fn the_users_choice_is_set_and_cleared() {
        let mut database = with_transactions(&[None]);
        let tx = database.transactions[0].id;
        let travel = key(&database, BuiltinCategory::Travel);
        database.set_transaction_category(tx, Some(travel)).unwrap();
        assert_eq!(database.transaction(tx).unwrap().category_id, Some(travel));
        assert_eq!(database.set_transaction_category(tx, Some(999_999)), Err(ReportDataError::UnknownCategory));
        assert_eq!(database.set_transaction_category(999_999, None), Err(ReportDataError::UnknownTransaction));
        database.set_transaction_category(tx, None).unwrap();
        assert_eq!(database.transaction(tx).unwrap().category_id, None);
    }

    #[test]
    fn a_batch_sets_the_category_of_the_given_transactions_only() {
        let mut database = with_transactions(&[None, None, None]);
        let ids: Vec<u64> = database.transactions.iter().map(|tx| tx.id).collect();
        let travel = key(&database, BuiltinCategory::Travel);
        let chosen: HashSet<u64> = [ids[0], ids[1], 999_999].into();

        assert_eq!(database.set_transactions_category(&chosen, Some(travel)), Ok(2));
        assert_eq!(database.set_transactions_category(&chosen, Some(travel)), Ok(0), "nothing left to change");
        let categories: Vec<Option<u64>> = database.transactions.iter().map(|tx| tx.category_id).collect();
        assert_eq!(categories, [Some(travel), Some(travel), None]);

        let before = database.clone();
        assert_eq!(database.set_transactions_category(&chosen, Some(999_999)), Err(ReportDataError::UnknownCategory));
        assert_eq!(database, before);
        assert_eq!(database.set_transactions_category(&chosen, None), Ok(2), "back to the rules");
    }

    #[test]
    fn rules_are_validated_and_stored_normalised() {
        let mut database = with_transactions(&[]);
        let other = key(&database, BuiltinCategory::Other);
        let id = database
            .add_rule(CategoryRule {
                id: 77,
                category_id: other,
                conditions: vec![
                    RuleCondition::CounterpartyIban("de89 3704 0044 0532 0130 00".to_string()),
                    RuleCondition::CreditorId("de98 zzz0 9999 9999 99".to_string()),
                    RuleCondition::MandateReference(" mndt-1 ".to_string()),
                    RuleCondition::TransactionCode(" 105 ".to_string()),
                    RuleCondition::CounterpartyContains("  REWE  ".to_string()),
                    RuleCondition::Direction(Direction::Out),
                    RuleCondition::AmountBetween { min: eur(0), max: eur(0) },
                    RuleCondition::Account(1),
                ],
                enabled: false,
            })
            .unwrap();
        assert_ne!(id, 77, "ids are assigned");
        let stored = &database.category_rules()[0];
        assert_eq!(
            stored.conditions[..5],
            [
                RuleCondition::CounterpartyIban("DE89370400440532013000".to_string()),
                RuleCondition::CreditorId("DE98ZZZ09999999999".to_string()),
                RuleCondition::MandateReference("MNDT-1".to_string()),
                RuleCondition::TransactionCode("105".to_string()),
                RuleCondition::CounterpartyContains("REWE".to_string()),
            ]
        );
        assert!(!stored.enabled);
    }

    #[test]
    fn invalid_rules_change_nothing() {
        let mut database = with_transactions(&[]);
        let other = key(&database, BuiltinCategory::Other);
        let text = |s: &str| RuleCondition::TextContains(s.to_string());
        let condition = |index, problem| ReportDataError::Condition { index, problem };
        let before = database.clone();
        for (conditions, category_id, expected) in [
            (vec![], other, ReportDataError::NoConditions),
            (vec![text("ab"); 9], other, ReportDataError::TooManyConditions),
            (
                vec![RuleCondition::Direction(Direction::In), RuleCondition::Account(1)],
                other,
                ReportDataError::NoIdentifyingCondition,
            ),
            (vec![text("ab")], 999_999, ReportDataError::UnknownCategory),
            (vec![text("a!")], other, condition(0, ConditionError::TextTooShort)),
            (vec![text("ab"), text(&"x".repeat(101))], other, condition(1, ConditionError::TextTooLong)),
            (
                vec![RuleCondition::CounterpartyIban("DE00370400440532013000".to_string())],
                other,
                condition(0, ConditionError::InvalidIban),
            ),
            (
                vec![RuleCondition::CreditorId("DE97ZZZ09999999999".to_string())],
                other,
                condition(0, ConditionError::InvalidCreditorId),
            ),
            (
                vec![RuleCondition::MandateReference("Ä".to_string())],
                other,
                condition(0, ConditionError::InvalidMandate),
            ),
            (
                vec![RuleCondition::MandateReference("x".repeat(36))],
                other,
                condition(0, ConditionError::InvalidMandate),
            ),
            (
                vec![RuleCondition::TransactionCode("1-5".to_string())],
                other,
                condition(0, ConditionError::InvalidTransactionCode),
            ),
            (
                vec![text("ab"), RuleCondition::AmountBetween { min: eur(10), max: eur(9) }],
                other,
                condition(1, ConditionError::InvalidAmountRange),
            ),
            (
                vec![text("ab"), RuleCondition::AmountBetween { min: eur(-1), max: eur(9) }],
                other,
                condition(1, ConditionError::InvalidAmountRange),
            ),
            (
                vec![
                    text("ab"),
                    RuleCondition::AmountBetween {
                        min: eur(1),
                        max: Money::from_minor(9, Currency::new("USD").unwrap()),
                    },
                ],
                other,
                condition(1, ConditionError::InvalidAmountRange),
            ),
            (vec![text("ab"), RuleCondition::Account(999)], other, condition(1, ConditionError::UnknownAccount)),
        ] {
            assert_eq!(database.add_rule(rule(category_id, conditions.clone())), Err(expected), "{conditions:?}");
        }
        assert_eq!(
            database.update_rule(CategoryRule { id: 5, ..rule(other, vec![text("ab")]) }),
            Err(ReportDataError::UnknownRule)
        );
        assert!(!database.remove_rule(5));
        assert_eq!(database, before);
    }

    #[test]
    fn rules_can_be_changed_and_removed() {
        let mut database = with_transactions(&[]);
        let (other, travel) = (key(&database, BuiltinCategory::Other), key(&database, BuiltinCategory::Travel));
        let id = database.add_rule(rule(other, vec![RuleCondition::TextContains("Hotel".to_string())])).unwrap();
        let changed = CategoryRule {
            id,
            category_id: travel,
            conditions: vec![RuleCondition::CounterpartyIs(" Inn ".to_string())],
            enabled: false,
        };
        database.update_rule(changed).unwrap();
        assert_eq!(
            database.category_rules(),
            [CategoryRule {
                id,
                category_id: travel,
                conditions: vec![RuleCondition::CounterpartyIs("Inn".to_string())],
                enabled: false
            }]
        );
        assert!(database.remove_rule(id));
        assert!(database.category_rules().is_empty());
    }

    #[test]
    fn removing_an_account_removes_rules_only_for_it() {
        let mut database = with_transactions(&[]);
        let other = key(&database, BuiltinCategory::Other);
        let account = database.add_account("B", "Card".to_string(), AccountType::CreditCard, eur(0));
        let text = RuleCondition::TextContains("Hotel".to_string());
        database.add_rule(rule(other, vec![text.clone(), RuleCondition::Account(account)])).unwrap();
        let kept = database.add_rule(rule(other, vec![text, RuleCondition::Account(1)])).unwrap();

        database.remove_account(account);

        assert_eq!(database.category_rules().iter().map(|r| r.id).collect::<Vec<_>>(), [kept]);
    }

    #[test]
    fn report_settings_are_validated() {
        let mut database = Database::empty();
        for day in [0, 29, 255] {
            assert_eq!(database.set_period_mode(PeriodMode::FixedDay(day)), Err(ReportDataError::InvalidPeriodDay));
        }
        assert_eq!(database.report_settings().period, PeriodMode::Salary);
        database.set_period_mode(PeriodMode::FixedDay(28)).unwrap();
        assert_eq!(database.report_settings().period, PeriodMode::FixedDay(28));

        assert_eq!(database.set_builtin_rule_enabled("no-such-rule", false), Err(ReportDataError::UnknownBuiltinRule));
        for id in ["supermarket-rewe", "fuel-aral", "supermarket-rewe"] {
            database.set_builtin_rule_enabled(id, false).unwrap();
        }
        assert_eq!(database.report_settings().disabled_builtin_rules, ["fuel-aral", "supermarket-rewe"]);
        database.set_builtin_rule_enabled("fuel-aral", true).unwrap();
        database.set_builtin_rule_enabled("fuel-aral", true).unwrap();
        assert_eq!(database.report_settings().disabled_builtin_rules, ["supermarket-rewe"]);

        // A file's list may be unsorted or repeat an id: switching on still works.
        database.report_settings.disabled_builtin_rules =
            ["supermarket-rewe", "fuel-aral", "supermarket-rewe"].map(String::from).to_vec();
        database.set_builtin_rule_enabled("supermarket-rewe", true).unwrap();
        assert_eq!(database.report_settings().disabled_builtin_rules, ["fuel-aral"]);
    }

    #[test]
    fn budgets_are_validated_and_one_per_category() {
        let mut database = Database::empty();
        let groceries = key(&database, BuiltinCategory::Groceries);
        let salary = key(&database, BuiltinCategory::Salary);
        let march = Date::new(2026, 3, 1).unwrap();
        let before = database.clone();

        assert_eq!(database.set_budget(999, eur(100), march, false), Err(ReportDataError::UnknownCategory));
        assert_eq!(database.set_budget(salary, eur(100), march, false), Err(ReportDataError::NotSpendingCategory));
        assert_eq!(database.set_budget(groceries, eur(0), march, false), Err(ReportDataError::InvalidBudgetAmount));
        assert_eq!(database.set_budget(groceries, eur(-5), march, false), Err(ReportDataError::InvalidBudgetAmount));
        assert_eq!(database, before, "refused changes change nothing");

        let id = database.set_budget(groceries, eur(40_000), march, false).unwrap();
        assert_eq!(database.set_budget(groceries, eur(45_000), march, true), Ok(id), "the same budget");
        let budget = database.budget_for(groceries).unwrap();
        assert_eq!(budget.limits, [BudgetLimit { from: march, amount: eur(45_000) }], "the same period replaced");
        assert!(budget.rollover);
        assert!(database.remove_budget(id));
        assert!(!database.remove_budget(id));
        assert!(database.set_budget(groceries, eur(1), march, false).unwrap() > id, "ids aren't reused");
    }

    #[test]
    fn a_new_amount_applies_from_its_period_on_and_replaces_later_ones() {
        let mut database = Database::empty();
        let groceries = key(&database, BuiltinCategory::Groceries);
        let day = |month| Date::new(2026, month, 1).unwrap();
        let limit = |month, minor| BudgetLimit { from: day(month), amount: eur(minor) };

        database.set_budget(groceries, eur(40_000), day(1), false).unwrap();
        database.set_budget(groceries, eur(50_000), day(4), false).unwrap();
        database.set_budget(groceries, eur(50_000), day(5), false).unwrap();
        assert_eq!(database.budget_for(groceries).unwrap().limits, [limit(1, 40_000), limit(4, 50_000)], "unchanged");

        database.set_budget(groceries, eur(60_000), day(3), false).unwrap();
        assert_eq!(database.budget_for(groceries).unwrap().limits, [limit(1, 40_000), limit(3, 60_000)]);
        database.set_budget(groceries, eur(40_000), day(2), false).unwrap();
        assert_eq!(database.budget_for(groceries).unwrap().limits, [limit(1, 40_000)], "back to the earlier amount");
    }

    #[test]
    fn the_limits_hold() {
        let mut database = Database::empty();
        while database.categories().len() < MAX_CATEGORIES {
            let name = format!("C{}", database.categories().len());
            database
                .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), &name, CategoryColor::Blue)
                .unwrap();
        }
        assert_eq!(
            database.add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "One more", CategoryColor::Blue),
            Err(ReportDataError::TooManyCategories)
        );

        let other = key(&database, BuiltinCategory::Other);
        let template = rule(other, vec![RuleCondition::TextContains("ab".to_string())]);
        database.category_rules = (1..=MAX_RULES as u64).map(|id| CategoryRule { id, ..template.clone() }).collect();
        assert_eq!(database.add_rule(template), Err(ReportDataError::TooManyRules));

        let groceries = key(&database, BuiltinCategory::Groceries);
        let start = Date::new(2000, 1, 1).unwrap();
        let limits: Vec<BudgetLimit> = (0..MAX_BUDGET_LIMITS as i64)
            .map(|day| BudgetLimit { from: start.add_days(day), amount: eur(100 + day) })
            .collect();
        database.budgets = vec![Budget { id: 1, category_id: groceries, limits, rollover: false }];
        assert_eq!(
            database.set_budget(groceries, eur(1), start.add_days(10_000), false),
            Err(ReportDataError::TooManyBudgetLimits)
        );
        database.budgets = (1..=MAX_BUDGETS as u64)
            .map(|id| Budget { id, category_id: 10_000 + id, limits: Vec::new(), rollover: false })
            .collect();
        assert_eq!(database.set_budget(groceries, eur(1), start, false), Err(ReportDataError::TooManyBudgets));
    }

    fn series(name: &str, minor: i64) -> SeriesKey {
        SeriesKey { payee: PayeeKey::Name(name.to_string()), direction: Direction::Out, amount: eur(minor) }
    }

    #[test]
    fn a_marked_series_keeps_its_latest_earlier_keys_in_order() {
        let mut database = with_transactions(&[None]);
        let transaction = database.transactions[0].id;
        let start = Date::new(2026, 1, 1).unwrap();
        let count = ManualRecurring::MAX_EARLIER as i64 + 5;
        let earlier =
            |day: i64| crate::reports::EarlierSeries { key: series("verein", day), until: start.add_days(day) };
        let mark = ManualRecurring {
            key: series("verein", 3_000),
            cadence: crate::reports::Cadence::Monthly,
            next: None,
            transaction,
            earlier: (1..=count).rev().map(earlier).collect(),
        };
        database.set_manual_recurring(None, mark).unwrap();
        let kept = &database.report_settings().manual_recurring[0].earlier;
        assert_eq!(*kept, (6..=count).map(earlier).collect::<Vec<_>>());
    }

    #[test]
    fn rejected_continuations_are_kept_once_up_to_the_limit() {
        let mut database = with_transactions(&[None, None]);
        let [first, second] = [0, 1].map(|index| database.transactions[index].id);
        let unknown = database.reject_continuation(series("verein", 1), 9_999);
        assert_eq!(unknown, Err(ReportDataError::UnknownTransaction));
        let invalid = database.reject_continuation(series("Verein GmbH", 1), first);
        assert_eq!(invalid, Err(ReportDataError::InvalidSeries));
        assert!(database.report_settings().rejected_continuations.is_empty());

        for _ in 0..2 {
            database.reject_continuation(series("verein", 1), first).unwrap();
        }
        assert_eq!(database.report_settings().rejected_continuations.len(), 1, "once");
        for amount in 2..=MAX_REJECTED_CONTINUATIONS as i64 + 1 {
            database.reject_continuation(series("verein", amount), second).unwrap();
        }
        let kept = &database.report_settings().rejected_continuations;
        assert_eq!(kept.len(), MAX_REJECTED_CONTINUATIONS);
        assert_eq!(kept[0].key, series("verein", 2), "the oldest went");

        database.remove_transaction(second).unwrap();
        assert!(database.report_settings().rejected_continuations.is_empty(), "with its payment");
    }
}
