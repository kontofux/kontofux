/* model.rs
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

// The persisted types of categorisation and reports: categories, the user's
// rules, budgets and the report settings.
//
// **Every type in this file is part of the on-disk format**, exactly like
// those in `crate::model` (see its header): postcard is positional, so
// adding, removing, reordering or retyping a field or enum variant makes
// existing files undecodable. The format guard in `storage` covers every
// type and variant here through `schema::tests::sample_database`.
//
// Values are changed only through the validating `Database` mutators in
// `reports::edit`; the engine still copes with anything a file may hold
// (dangling ids, invalid rule texts), because decoding doesn't validate.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Date, Money};

/// A label for grouping transactions by what they were for (groceries,
/// rent, salary, …), at most two levels deep: a top-level category and
/// its children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: u64,
    /// The top-level category this one belongs to; `None` for a
    /// top-level category.
    pub parent_id: Option<u64>,
    /// Which default category this is, if it is one: built-in rules target
    /// these keys, and an unrenamed one shows its translated label.
    pub builtin: Option<BuiltinCategory>,
    /// The user's name for it; `None` shows the built-in label (core has
    /// no translations: the UI translates [`BuiltinCategory::label`]).
    /// Never `None` without `builtin`.
    pub name: Option<String>,
    /// What its amounts count as in reports. Set on a top-level category;
    /// its children always have the same role.
    pub role: CategoryRole,
    pub color: CategoryColor,
}

/// What a category's amounts count as in reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CategoryRole {
    /// Money spent (refunds booked to it lower it).
    Spending,
    /// Money received.
    Income,
    /// Money put aside: neither income nor spending.
    Saving,
    /// Left out of reports entirely (e.g. transfers between own accounts).
    Excluded,
}

/// A category's colour, one of a fixed palette the UI maps to theme
/// colours (light and dark variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CategoryColor {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Red,
    Pink,
    Purple,
    Brown,
    Slate,
}

impl CategoryColor {
    /// Every colour, in palette order.
    pub const ALL: [CategoryColor; 10] = [
        CategoryColor::Blue,
        CategoryColor::Teal,
        CategoryColor::Green,
        CategoryColor::Yellow,
        CategoryColor::Orange,
        CategoryColor::Red,
        CategoryColor::Pink,
        CategoryColor::Purple,
        CategoryColor::Brown,
        CategoryColor::Slate,
    ];
}

/// Declares [`BuiltinCategory`] together with its `ALL` list, so the list
/// can't miss a variant.
macro_rules! builtin_categories {
    ($($variant:ident),* $(,)?) => {
        /// The stable key of a default category (see
        /// `reports::builtin` for labels, parents, roles and colours).
        /// Persisted by position: append new keys, never reorder.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum BuiltinCategory {
            $($variant),*
        }

        impl BuiltinCategory {
            /// Every key, in the default tree's order: each top-level
            /// category directly followed by its children.
            pub const ALL: &'static [BuiltinCategory] = &[$(BuiltinCategory::$variant),*];
        }
    };
}

builtin_categories! {
    Income,
    Salary,
    Benefits,
    InterestDividends,
    Refunds,
    OtherIncome,
    Housing,
    RentMortgage,
    EnergyUtilities,
    InternetPhone,
    BroadcastingFee,
    Household,
    Groceries,
    Supermarket,
    Drugstore,
    EatingOut,
    Mobility,
    FuelCharging,
    PublicTransport,
    Car,
    TaxiSharing,
    Insurance,
    Health,
    Pharmacy,
    Doctors,
    Shopping,
    Clothing,
    Electronics,
    OnlineShopping,
    Subscriptions,
    Leisure,
    SportHobbies,
    Travel,
    CultureEvents,
    ChildrenFamily,
    Education,
    Cash,
    GiftsDonations,
    TaxesFees,
    Taxes,
    BankFees,
    SavingsInvestments,
    Other,
    Transfers,
    OwnAccounts,
    CreditCardStatement,
}

/// A user rule: transactions matching all its conditions get its category
/// unless the user chose one by hand (see `reports::rules` for the order
/// rules are tried in). Rule results are never written to transactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryRule {
    pub id: u64,
    pub category_id: u64,
    /// 1 to 8 conditions, at least one of them identifying (see
    /// [`RuleCondition::is_identifying`]).
    pub conditions: Vec<RuleCondition>,
    pub enabled: bool,
}

/// One condition of a [`CategoryRule`]. Identifiers are stored normalised
/// (upper case, no spaces); texts as the user typed them (trimmed) and
/// compared normalised (see `reports::text`): case, umlaut spelling and
/// punctuation don't matter, and "contains" matches whole words only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleCondition {
    CounterpartyIban(String),
    /// SEPA creditor identifier ("Gläubiger-ID").
    CreditorId(String),
    /// SEPA mandate reference.
    MandateReference(String),
    /// Bank transaction code ("Geschäftsvorfallcode", e.g. "153").
    TransactionCode(String),
    /// The whole counterparty name.
    CounterpartyIs(String),
    CounterpartyContains(String),
    PurposeContains(String),
    /// In the counterparty, purpose or booking text.
    TextContains(String),
    Direction(Direction),
    /// The amount's magnitude, inclusive, in this currency.
    AmountBetween {
        min: Money,
        max: Money,
    },
    /// Booked on this account.
    Account(u64),
}

impl RuleCondition {
    /// Whether this condition picks out particular transactions on its own
    /// (a counterparty, a text, a code); a rule needs at least one such
    /// condition, so that "all outgoing payments" can't be a rule.
    pub fn is_identifying(&self) -> bool {
        !matches!(self, RuleCondition::Direction(_) | RuleCondition::AmountBetween { .. } | RuleCondition::Account(_))
    }
}

/// Which way money moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    /// Received (amount above zero).
    In,
    /// Paid (amount below zero).
    Out,
}

/// A spending limit per report period for a category and its children.
/// One budget per category at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub id: u64,
    pub category_id: u64,
    /// The amounts over time, sorted by `from` without duplicates; never
    /// empty. A period's limit is the last one starting by the period's
    /// end, so changing the amount keeps earlier periods as they were.
    pub limits: Vec<BudgetLimit>,
    /// What is left of a period (or overspent) carries into the next one.
    pub rollover: bool,
}

/// A budget's amount from one day on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimit {
    /// The start of the period it was set in.
    pub from: Date,
    /// Above zero. Only reports in its currency use it.
    pub amount: Money,
}

/// How reports are set up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSettings {
    /// The report cycle of all accounts together, which groups and
    /// accounts follow unless they have their own.
    pub period: PeriodMode,
    /// Groups and accounts with a report cycle of their own, at most one
    /// per owner, each owner existing (see `Database::set_scope_period_mode`).
    pub scope_periods: Vec<ScopePeriod>,
    pub salary: SalaryChoice,
    /// Ids of built-in rules the user switched off (see
    /// `reports::builtin_rules`), sorted, without duplicates. Ids a newer
    /// build no longer knows are ignored.
    pub disabled_builtin_rules: Vec<String>,
    /// What the user said about detected recurring payments, at most one
    /// per key.
    pub recurring: Vec<RecurringOverride>,
    /// Recurring payments the user marked by hand, at most one per key
    /// (payee, direction, currency and an amount within 15 % or two
    /// currency units), but for those another one continues, which are kept
    /// for when that one is removed.
    pub manual_recurring: Vec<ManualRecurring>,
    /// The user's own accounts that aren't in Kontofux (a depot, an
    /// account at another bank): money to or from their IBANs moves
    /// between the user's accounts. At most one per IBAN.
    pub other_accounts: Vec<OtherAccount>,
    /// Payees the user said aren't own accounts when Kontofux suggested
    /// transfers to or from them (see `Analysis::transfer_suggestions`):
    /// never suggested again. Only `Iban` and `Name` keys, without
    /// duplicates.
    pub rejected_transfers: Vec<PayeeKey>,
    /// Payments the user said don't continue a recurring payment they were
    /// suggested for: never suggested for it again. The oldest first, without
    /// duplicates, at most 1,000.
    pub rejected_continuations: Vec<RejectedContinuation>,
}

/// The user's decision whether a transaction moved money between their
/// own accounts (`Transaction::transfer`); it wins over detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferMark {
    /// Money moved between the user's accounts, whether Kontofux found
    /// the other side or not.
    Transfer,
    /// Not a transfer between the user's accounts, whatever detection
    /// says: it counts by its category.
    NotTransfer,
}

/// One of the user's own accounts that isn't in Kontofux.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherAccount {
    pub id: u64,
    /// 1 to 60 characters, trimmed.
    pub name: String,
    /// Normalised (upper case, no spaces) and valid; no other account and
    /// none of the accounts in Kontofux has it.
    pub iban: String,
    pub kind: OtherAccountKind,
}

/// What an account outside Kontofux holds, which decides how money moved
/// there shows in reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OtherAccountKind {
    /// Savings or investments (a depot, a building society, an overnight
    /// money account): money moved there is saved.
    Savings,
    /// Another everyday account (a joint account, one at another bank).
    Everyday,
}

/// A group's or an account's own report cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePeriod {
    pub owner: PeriodOwner,
    pub mode: PeriodMode,
}

/// What can have a report cycle of its own besides all accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PeriodOwner {
    /// An account group, by id.
    Group(u64),
    /// An account, by id.
    Account(u64),
}

/// A recurring payment the user marked by hand ("Mark as Recurring…"): it
/// counts as reliable at once, even after a single payment. It takes the
/// payee's payments in its direction and currency whose amount is within
/// 15 % or two currency units of `key.amount` or of the latest one (and
/// `transaction`), and merges with a series detection finds for the same key,
/// its own settings winning. `key.amount` is expected until a payment comes
/// after `transaction`, then the latest amount. The payments of its `earlier`
/// keys are its past.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualRecurring {
    /// Payee, direction and the expected amount.
    pub key: SeriesKey,
    pub cadence: Cadence,
    /// The next payment as the user set it; `None` to follow the payments
    /// (one cadence after the latest). It applies until a payment comes
    /// within half a cadence before it, other than `transaction`.
    pub next: Option<Date>,
    /// The payment it was marked on, which belongs to it whatever its
    /// amount or payee (it may no longer exist).
    pub transaction: u64,
    /// The keys it had before its payee, mandate or amount changed, with
    /// `until` ascending, at most [`ManualRecurring::MAX_EARLIER`].
    pub earlier: Vec<EarlierSeries>,
}

impl ManualRecurring {
    /// How many earlier keys are kept.
    pub const MAX_EARLIER: usize = 20;
}

/// What a recurring payment was known by until it changed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierSeries {
    pub key: SeriesKey,
    /// The last day on which a payment by that key belongs to it: the day of
    /// its last one, or the day before it changed.
    pub until: Date,
}

/// A payment that doesn't continue a recurring payment, as the user said.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedContinuation {
    pub key: SeriesKey,
    pub transaction: u64,
}

/// Without whom it pays.
impl fmt::Debug for EarlierSeries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EarlierSeries").field("until", &self.until).finish_non_exhaustive()
    }
}

/// Without whom it pays.
impl fmt::Debug for RejectedContinuation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RejectedContinuation").field("transaction", &self.transaction).finish_non_exhaustive()
    }
}

/// How often a recurring payment comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Cadence {
    Weekly,
    BiWeekly,
    Monthly,
    BiMonthly,
    Quarterly,
    HalfYearly,
    Yearly,
}

/// The user's decision about one detected recurring payment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurringOverride {
    pub key: SeriesKey,
    pub decision: RecurringDecision,
}

/// Identifies a recurring payment across analyses: who it is with, which
/// way the money moves and its amount when the user decided. A decision
/// applies to the payee's series in that direction and currency whose
/// expected amount is nearest (within 15 % or two currency units), so a
/// price change keeps it and another subscription with the same payee
/// isn't affected.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SeriesKey {
    pub payee: PayeeKey,
    pub direction: Direction,
    /// The magnitude of the expected amount, above zero.
    pub amount: Money,
}

/// Who a recurring payment is with, by the strongest identifier its
/// transactions carry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PayeeKey {
    /// A SEPA direct debit: creditor identifier and mandate reference,
    /// normalised (upper case, no spaces).
    Mandate { creditor_id: String, mandate: String },
    /// The counterparty's IBAN, normalised.
    Iban(String),
    /// The counterparty's name key (normalised, legal form left out, as
    /// for payers of a salary).
    Name(String),
}

/// What the user said about a recurring payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecurringDecision {
    /// It only looks regular: don't list or forecast it.
    NotRecurring,
    /// It has ended with the payment on `last`; a later payment means it
    /// resumed, and the decision no longer applies.
    Ended { last: Date },
}

/// Where report periods start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeriodMode {
    /// When the salary arrives (calendar months if none is found).
    #[default]
    Salary,
    CalendarMonth,
    /// On this day of every month, 1 to 28.
    FixedDay(u8),
}

/// Which income anchors salary periods.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SalaryChoice {
    /// Detected, apart from payers the user said aren't their salary.
    Automatic { rejected: Vec<PayerKey> },
    /// The user chose this payer.
    Confirmed(PayerKey),
}

impl Default for SalaryChoice {
    fn default() -> Self {
        SalaryChoice::Automatic { rejected: Vec::new() }
    }
}

/// Identifies who pays an income: the payer's IBAN where known, and the
/// normalised name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PayerKey {
    pub iban: Option<String>,
    pub name: String,
}
