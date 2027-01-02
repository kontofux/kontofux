/* mod.rs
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

// Categories, rules and reports (design: docs/architecture.md, section 2).
//
// Pure functions over a `Database`: no I/O, no clock, no translations, no
// globals. The persisted types are in `model`, their only mutators in
// `edit`; `rules` computes which category a transaction counts under,
// `salary` which income starts report periods and `periods` lays them
// out. `Analysis` (`analysis`) is the snapshot reports are computed from,
// `aggregate`, `budgets`, `uncategorised`, `recurring`, `forecast` and
// `outlook` its queries; `planned` finds what the user ordered and `card_bills`
// what credit cards will debit; `usual` says what earlier periods let expect and `alerts` picks
// what needs attention.

mod aggregate;
mod alerts;
mod analysis;
mod budgets;
mod builtin;
mod card_bills;
mod change;
mod edit;
mod forecast;
mod model;
mod outlook;
mod periods;
mod planned;
mod recurring;
mod rules;
mod salary;
mod scope;
mod stats;
mod text;
mod transfers;
mod uncategorised;
mod usual;

pub use aggregate::{
    Average, CategoryLine, CategoryTrendPoint, LineKind, Pace, PeriodReport, Selection, TrendPoint, Usual, UsualAmount,
};
pub use alerts::{needs_attention, AlertLevel, Attention, MAX_ATTENTION_ITEMS};
pub use analysis::Analysis;
pub use budgets::{BudgetPace, BudgetStatus, BudgetSuggestion, PausedBudget, BUDGET_NEAR_PERMILLE};
pub(crate) use builtin::default_categories;
pub use builtin::{builtin_rules, BuiltinMatcher, BuiltinRule};
pub use card_bills::{CardBillPreview, EarlierBills};
pub use change::{Gap, GapReason, Moved, PeriodChange};
pub use edit::{CategoryDeletion, CategoryPlacement, ConditionError, ReportDataError};
pub use forecast::{AheadPayment, ForecastDay, ProjectedDay, Shortfall};
pub use model::{
    Budget, BudgetLimit, BuiltinCategory, Cadence, Category, CategoryColor, CategoryRole, CategoryRule, Direction,
    EarlierSeries, ManualRecurring, OtherAccount, OtherAccountKind, PayeeKey, PayerKey, PeriodMode, PeriodOwner,
    RecurringDecision, RecurringOverride, RejectedContinuation, ReportSettings, RuleCondition, SalaryChoice,
    ScopePeriod, SeriesKey, TransferMark,
};
pub use outlook::{
    AccountOutlook, BankList, ExpectedPayment, ExpectedSource, LateSalary, LaterBill, LowPoint, Outlook, OutlookPeriod,
};
pub use periods::{Month, NextSalary, Period, PeriodStart, MAX_PERIODS};
pub(crate) use planned::awaited_transfers;
pub use planned::Certainty;
pub use recurring::{
    AmountKind, Continued, PriceChange, ProposalError, RecurringProposal, RecurringReport, RecurringSeries,
    SeriesStatus, SuggestedPayment, MAX_LATE_DAYS, MIN_FORECAST_CONFIDENCE,
};
pub use rules::{suggest_rule, Assignment, AssignmentSource, Categoriser};
pub use salary::{
    PayDay, SalaryAnalysis, SalaryAnchor, SalaryCandidate, SalaryPayment, Shift, MAX_PAYER_NAME_LEN,
    MAX_REJECTED_PAYERS,
};
pub use scope::{PeriodSource, ReportScope, ScopePeriodMode};
pub(crate) use text::normalize_capped;
pub use text::{normalize_text, MAX_TRANSACTION_TEXT_LEN};
pub use transfers::{
    SuggestionReason, Transfer, TransferCounterpart, TransferFound, TransferSuggestion, MAX_TRANSFER_SUGGESTIONS,
    PAIR_WINDOW_DAYS,
};
pub use uncategorised::{UncategorisedGroup, UncategorisedGroups};
pub use usual::{MAX_USUAL_PERIODS, MIN_USUAL_PERIODS};

/// Most categories a database may hold.
pub const MAX_CATEGORIES: usize = 1_000;
/// Most budgets a database may hold.
pub const MAX_BUDGETS: usize = 1_000;
/// Most amounts one budget keeps over time (one per period at most).
pub const MAX_BUDGET_LIMITS: usize = MAX_PERIODS;
/// Most decisions about recurring payments a database may hold.
pub const MAX_RECURRING_OVERRIDES: usize = 5_000;
/// Most recurring payments marked by hand a database may hold.
pub const MAX_MANUAL_RECURRING: usize = 1_000;
/// Most accounts outside Kontofux a database may hold.
pub const MAX_OTHER_ACCOUNTS: usize = 100;
/// Most payees rejected as own accounts a database may hold.
pub const MAX_REJECTED_TRANSFERS: usize = 1_000;
/// Most payments said not to continue a recurring one: more replace the
/// oldest.
pub const MAX_REJECTED_CONTINUATIONS: usize = 1_000;
/// Longest name of an account outside Kontofux, in characters.
pub const MAX_OTHER_ACCOUNT_NAME_CHARS: usize = 60;
/// Most rules a database may hold.
pub const MAX_RULES: usize = 5_000;
/// Most conditions of one rule.
pub const MAX_CONDITIONS: usize = 8;
/// Longest category name, in characters.
pub const MAX_CATEGORY_NAME_CHARS: usize = 60;
/// Fewest letters and digits a rule text has, normalised.
pub const MIN_RULE_TEXT_CHARS: usize = 2;
/// Longest rule text, in characters, as typed and normalised.
pub const MAX_RULE_TEXT_CHARS: usize = 100;
/// Longest SEPA mandate reference.
pub const MAX_MANDATE_CHARS: usize = 35;
