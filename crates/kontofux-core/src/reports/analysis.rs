/* analysis.rs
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

// The analysis snapshot (design: docs/architecture.md, "Reports engine"): built
// once per database state and day by one pass over the transactions plus
// sorts, then queried many times (`aggregate`) without the database.
//
// It holds every transaction as a compact row sorted by day (amount,
// account, effective category, own-transfer counterpart: transfers between
// the user's accounts are found here, see `reports::transfers`), the category
// tree with each category's role, the accounts' types and balances, the
// salary detection, the periods of every report cycle in use (all
// accounts', and those of groups and accounts with their own), the
// budgets, the uncategorised transactions grouped by payee and the
// recurring payments.
// Holds no reference to the database, so the GUI can build it on a worker
// thread and share it.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::card_bills::{LinkedCard, ReturnedBill};
use super::change::DepotFacts;
use super::model::{Budget, BuiltinCategory, CategoryRole, OtherAccountKind, PeriodMode};
use super::periods::{self, NextSalary, Period};
use super::planned::{Plans, Source};
use super::recurring::{self, Detected, Occurrence};
use super::rules::{self, Assignment, AssignmentSource, Categoriser};
use super::salary::{self, Payment, SalaryAnalysis, Signals};
use super::scope::ReportScope;
use super::stats::median;
use super::text::normalize_text;
use super::transfers::{
    group_suggestions, match_pairs, PairCandidate, PairContext, SuggestionMember, SuggestionSigns, Transfer,
    TransferCounterpart, TransferFound, TransferSuggestion,
};
use super::uncategorised::{Collected, Collector, Member};
use crate::depot::{DepotPaymentSuggestion, SecuritiesTrades};
use crate::known_balance::BalanceTrace;
use crate::payments::date_of;
use crate::sepa::validate_any_iban;
use crate::{AccountType, Currency, Database, Date, Money, Timestamp, Transaction, TransactionSource};

/// From this many transactions in a usual period on, a checking account is
/// in regular use, so a period without any is a gap in its history.
const REGULAR_USE: i128 = 3;
/// No index (no category, no own-transfer counterpart).
pub(super) const NONE: u32 = u32::MAX;

/// The other side of a row that moved money between the user's accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Counterpart {
    /// Not such a transfer.
    None,
    /// An account in Kontofux, by index into `Analysis::accounts`.
    Account(u32),
    /// An account outside Kontofux, by index into
    /// `Analysis::other_accounts`.
    Other(u32),
    /// The user marked it a transfer; the other account isn't known.
    Unknown,
}

impl Counterpart {
    /// The index of the account in Kontofux on the other side, or
    /// [`NONE`].
    pub(super) fn account(self) -> u32 {
        match self {
            Counterpart::Account(index) => index,
            _ => NONE,
        }
    }

    pub(super) fn is_transfer(self) -> bool {
        self != Counterpart::None
    }
}

/// One transaction as reports see it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Row {
    pub transaction: u64,
    /// Minor units of `currency`, signed.
    pub amount: i64,
    /// The booking date, at most the analysis day: entries the bank dates
    /// later (pending card payments, a booking for Monday) are money
    /// already committed and count in the current period, unless they are
    /// dated after its end.
    pub day: Date,
    /// The booking date as the bank gives it.
    pub booked: Date,
    /// Index into `Analysis::accounts`.
    pub account: u32,
    /// Index into `Analysis::categories`, or [`NONE`].
    pub category: u32,
    /// For a transfer between own accounts, the other side.
    pub counterpart: Counterpart,
    pub currency: Currency,
    pub pending: bool,
    /// Index into `Analysis::recurring` of the series it belongs to, or
    /// [`NONE`].
    pub series: u32,
    /// A payment of the salary that starts periods.
    pub salary: bool,
    /// For a securities trade found by its text, the index into
    /// `Analysis::trade_depots`; else [`NONE`].
    pub trade: u32,
    /// For a card bill (the built-in category), the index into
    /// `Analysis::bill_cards`; else [`NONE`].
    pub bill: u32,
}

/// What reports need of a known account.
#[derive(Debug, Clone, Copy)]
pub(super) struct AccountInfo {
    pub account_type: AccountType,
    /// Its booked balance, in its currency.
    pub balance: Money,
}

/// A category as reports see it.
#[derive(Debug, Clone, Copy)]
pub(super) struct CategoryNode {
    pub id: u64,
    /// Index of the top-level category, `None` for a top-level one (or a
    /// child whose parent no longer exists).
    pub parent: Option<u32>,
    /// The top-level category's role.
    pub role: CategoryRole,
    pub builtin: Option<BuiltinCategory>,
}

/// The periods of one report cycle.
#[derive(Debug)]
pub(super) struct ScopePlan {
    pub mode: PeriodMode,
    /// Oldest first; the last is the current one (never empty).
    pub periods: Vec<Period>,
    /// Per period: the checking accounts (by index) whose history has a gap
    /// there, e.g. between an old file and the first sync.
    pub gaps: Vec<Vec<u32>>,
    /// In salary mode with a salary: when the next one is due.
    pub next_salary: Option<NextSalary>,
    /// The period after the current one.
    pub next: Period,
}

/// Everything reports need from one database state, as of one day. See
/// the module documentation; queries are in `reports::aggregate`.
#[derive(Debug)]
pub struct Analysis {
    pub(super) today: Date,
    /// Sorted by (day, transaction id).
    pub(super) rows: Vec<Row>,
    pub(super) assignments: HashMap<u64, Assignment>,
    pub(super) categories: Vec<CategoryNode>,
    pub(super) category_index: HashMap<u64, u32>,
    /// Account ids by index (accounts first, then ids only transactions
    /// name).
    pub(super) accounts: Vec<u64>,
    /// Per account index: how many transactions in each currency.
    pub(super) currency_counts: Vec<BTreeMap<Currency, usize>>,
    /// Per account index: the day of its earliest transaction, if any.
    pub(super) account_earliest: Vec<Option<Date>>,
    /// Per account index: it has money in from the user's other accounts or
    /// of an excluded category (a card's payment as it books it). A card
    /// whose bank gives only purchases has none.
    pub(super) books_payments: Vec<bool>,
    /// Per account index: its type and balance, if it is a known account.
    pub(super) account_info: Vec<Option<AccountInfo>>,
    /// Per account index: what its balance was, if it is a known account.
    pub(super) traces: Vec<Option<BalanceTrace>>,
    /// Per account index: the account it is at the bank, itself unless it is
    /// a separate copy (`Database::bank_account_of`).
    pub(super) bank_accounts: Vec<u32>,
    /// Per account index: when its bank was last asked, if ever.
    pub(super) last_read: Vec<Option<Timestamp>>,
    /// Per account index: the day of the last balance its bank or the user gave
    /// with one.
    pub(super) balance_told: Vec<Option<Date>>,
    /// Per account index: the day its entries and balance are known up to.
    pub(super) known_to: Vec<Date>,
    /// Per account index: its group, if it is a known account.
    pub(super) account_groups: Vec<Option<u64>>,
    /// The earliest booking date of any transaction (`today` without).
    pub(super) earliest: Date,
    pub(super) salary: SalaryAnalysis,
    /// One per report cycle in use; the first is that of all accounts.
    pub(super) plans: Vec<ScopePlan>,
    /// Per account index: the index of its plan in `plans`.
    pub(super) account_plans: Vec<u32>,
    /// By group id: the index of its plan in `plans`.
    pub(super) group_plans: HashMap<u64, u32>,
    pub(super) budgets: Vec<Budget>,
    /// Transactions without a category, by payee.
    pub(super) uncategorised: Vec<Collected>,
    /// Transactions without a category nor a payee.
    pub(super) uncategorised_ungrouped: Vec<Member>,
    /// The user's accounts outside Kontofux: id and kind, by index.
    pub(super) other_accounts: Vec<(u64, OtherAccountKind)>,
    /// Transactions that may be transfers, by payee.
    pub(super) transfer_suggestions: Vec<TransferSuggestion>,
    /// Transactions that may pay for a securities account's entries.
    pub(super) depot_payment_suggestions: Vec<DepotPaymentSuggestion>,
    /// The recurring payments over all accounts, sorted (see
    /// `RecurringReport::series`).
    pub(super) recurring: Vec<Detected>,
    /// What the user ordered and the banks still have to pay.
    pub(super) planned: Plans,
    /// The credit cards whose bills can be foreseen.
    pub(super) linked_cards: Vec<LinkedCard>,
    /// By transaction id: the card (its account at the bank, by index) a bill
    /// pays whose text could mean several of them.
    pub(super) shared_bills: HashMap<u64, u32>,
    /// The bookings that gave the money of a card's bill back
    /// (`reports::card_bills`).
    pub(super) returned_bills: HashMap<u64, ReturnedBill>,
    /// The entries of credit cards that took a payment to them back.
    pub(super) card_returns: HashSet<u64>,
    /// Entries the bank dates after today, by
    /// transaction id: their counterparty.
    pub(super) ahead: HashMap<u64, String>,
    /// The securities accounts (by index) trades found by their text may be
    /// with: the few different sets (see `Row::trade`).
    pub(super) trade_depots: Vec<Vec<u32>>,
    /// The credit cards (by index) card bills may be for: the few
    /// different sets (see `Row::bill`); empty for a card not in Kontofux.
    /// With whether the bill's text names them (by their scheme, or there is
    /// no other card).
    pub(super) bill_cards: Vec<(Vec<u32>, bool)>,
    /// By transaction id: the index of its series in `recurring`.
    pub(super) series_of: HashMap<u64, u32>,
    /// By transaction id: the index of the series in `recurring` it may
    /// continue, as the user is asked.
    pub(super) suggested_for: HashMap<u64, u32>,
    /// The securities accounts, what a period's change needs of them.
    pub(super) depots: Vec<DepotFacts>,
    /// By transaction id: the index into `rows` of the payments linked to
    /// the securities accounts' entries.
    pub(super) depot_payment_rows: HashMap<u64, u32>,
}

impl Analysis {
    /// Analyses `database` as of `today`: categorises every transaction,
    /// detects the salary and lays out the periods.
    pub fn build(database: &Database, today: Date) -> Analysis {
        let categoriser = Categoriser::new(database);

        let category_index: HashMap<u64, u32> =
            database.categories.iter().enumerate().map(|(index, c)| (c.id, index as u32)).collect();
        let categories: Vec<CategoryNode> = database
            .categories
            .iter()
            .map(|category| {
                let parent = category
                    .parent_id
                    .and_then(|id| category_index.get(&id).copied())
                    .filter(|&index| database.categories[index as usize].parent_id.is_none());
                let role = parent.map_or(category.role, |index| database.categories[index as usize].role);
                CategoryNode { id: category.id, parent, role, builtin: category.builtin }
            })
            .collect();

        let mut accounts: Vec<u64> = Vec::new();
        let mut account_info: Vec<Option<AccountInfo>> = Vec::new();
        let mut account_groups: Vec<Option<u64>> = Vec::new();
        let mut account_index: HashMap<u64, u32> = HashMap::new();
        for group in &database.account_groups {
            for account in &group.accounts {
                account_index.entry(account.id).or_insert_with(|| {
                    accounts.push(account.id);
                    account_info
                        .push(Some(AccountInfo { account_type: account.account_type, balance: account.balance }));
                    account_groups.push(Some(group.id));
                    (accounts.len() - 1) as u32
                });
            }
        }
        let mut index_of = |id: u64| {
            *account_index.entry(id).or_insert_with(|| {
                accounts.push(id);
                account_info.push(None);
                (accounts.len() - 1) as u32
            })
        };

        let mut signs = SuggestionSigns::new(database);
        let (assigned, trades) = assign(database, &categoriser, &mut signs);
        let other_accounts: Vec<(u64, OtherAccountKind)> =
            database.report_settings.other_accounts.iter().map(|other| (other.id, other.kind)).collect();
        let other_index: HashMap<u64, u32> =
            other_accounts.iter().enumerate().map(|(index, &(id, _))| (id, index as u32)).collect();
        let tracked: HashSet<u64> = database.accounts().map(|account| account.id).collect();
        let mut suggestions = Vec::new();

        let mut assignments = HashMap::with_capacity(database.transactions.len());
        let mut rows = Vec::with_capacity(database.transactions.len());
        let mut uncategorised = Collector::default();
        let mut occurrences = Vec::new();
        let mut ahead = HashMap::new();
        let mut trade_depots: Vec<Vec<u32>> = Vec::new();
        let mut bill_cards: Vec<(Vec<u32>, bool)> = Vec::new();
        let card_names = CardNames::new(database);
        let recurring_window =
            today.add_days(-recurring::LONG_LOOKBACK_DAYS)..=today.add_days(recurring::LOOKAHEAD_DAYS);
        let rule_specificity: HashMap<u64, u32> = database
            .category_rules
            .iter()
            .map(|rule| (rule.id, rules::user_rule_specificity(&rule.conditions)))
            .collect();
        for (tx, &assignment) in database.transactions.iter().zip(&assigned) {
            assignments.insert(tx.id, assignment);
            let counterpart = match assignment.transfer.map(|transfer| transfer.counterpart) {
                None => Counterpart::None,
                Some(TransferCounterpart::Account(id)) => Counterpart::Account(index_of(id)),
                Some(TransferCounterpart::OtherAccount(id)) => {
                    other_index.get(&id).map_or(Counterpart::Unknown, |&index| Counterpart::Other(index))
                }
                Some(TransferCounterpart::Unknown) => Counterpart::Unknown,
            };
            if !counterpart.is_transfer() && tracked.contains(&tx.account_id) {
                if let Some((reason, key)) = signs.of(tx) {
                    suggestions.push(SuggestionMember {
                        transaction: tx.id,
                        reason,
                        key,
                        name: tx.counterparty.trim().chars().take(salary::MAX_PAYER_NAME_LEN).collect(),
                        date: tx.booking_date,
                        amount: tx.amount,
                    });
                }
            }
            let account = index_of(tx.account_id);
            let day = tx.booking_date.min(today);
            if tx.booking_date > today {
                ahead.insert(tx.id, tx.counterparty.trim().chars().take(salary::MAX_PAYER_NAME_LEN).collect());
            }
            // What a rule for a group of uncategorised ones could take over.
            match assignment.source {
                AssignmentSource::Uncategorised => {
                    uncategorised.add(tx, account, day);
                    uncategorised.add_automatic(tx, 0);
                }
                AssignmentSource::Builtin(_) | AssignmentSource::SecuritiesTrade => {
                    uncategorised.add_automatic(tx, 0);
                }
                AssignmentSource::Rule(id) => {
                    uncategorised.add_automatic(tx, rule_specificity.get(&id).copied().unwrap_or(0));
                }
                AssignmentSource::Manual { .. } | AssignmentSource::OwnTransfer => {}
            }
            let trade = trades.get(&tx.id).map_or(NONE, |depots| {
                let depots: Vec<u32> = depots.iter().map(|&depot| index_of(depot)).collect();
                let known = trade_depots.iter().position(|known| *known == depots);
                known.unwrap_or_else(|| {
                    trade_depots.push(depots);
                    trade_depots.len() - 1
                }) as u32
            });
            let category = assignment.category_id.and_then(|id| category_index.get(&id).copied()).unwrap_or(NONE);
            let is_bill =
                category != NONE && categories[category as usize].builtin == Some(BuiltinCategory::CreditCardStatement);
            let bill = if is_bill {
                let (cards, named) = card_names.cards_of(tx);
                let cards = (cards.into_iter().map(&mut index_of).collect(), named);
                let known = bill_cards.iter().position(|known| *known == cards);
                known.unwrap_or_else(|| {
                    bill_cards.push(cards);
                    bill_cards.len() - 1
                }) as u32
            } else {
                NONE
            };
            // Recurring payments: not of excluded categories (a card
            // statement), but transfers between own accounts (savings).
            let excluded = category != NONE && categories[category as usize].role == CategoryRole::Excluded;
            if recurring_window.contains(&tx.booking_date) && (counterpart.is_transfer() || !excluded) {
                occurrences.extend(Occurrence::new(tx, account, counterpart, assignment.category_id));
            }
            rows.push(Row {
                transaction: tx.id,
                amount: tx.amount.minor(),
                day,
                booked: tx.booking_date,
                account,
                category,
                counterpart,
                currency: tx.amount.currency(),
                pending: !tx.status.is_booked(),
                series: NONE,
                salary: false,
                trade,
                bill,
            });
        }
        rows.sort_unstable_by_key(|row| (row.day, row.transaction));
        let depots = DepotFacts::of_database(database, &account_index);
        let linked: HashSet<u64> =
            depots.iter().flat_map(|depot| &depot.entries).filter_map(|entry| entry.payment.transaction()).collect();
        let depot_payment_rows: HashMap<u64, u32> = (0..)
            .zip(&rows)
            .filter(|(_, row)| linked.contains(&row.transaction))
            .map(|(index, row)| (row.transaction, index))
            .collect();
        let depot_payment_suggestions: Vec<DepotPaymentSuggestion> = database
            .depot_payment_suggestions(today)
            .into_iter()
            // Money already moved between own accounts another way.
            .filter(|suggestion| assignments.get(&suggestion.transaction).is_none_or(|a| a.transfer.is_none()))
            .collect();

        let linked_cards = LinkedCard::all(database, |id| account_index.get(&id).copied());
        account_groups.resize(accounts.len(), None);
        let (uncategorised, uncategorised_ungrouped) = uncategorised.finish();
        let mut currency_counts = vec![BTreeMap::new(); accounts.len()];
        let mut account_earliest: Vec<Option<Date>> = vec![None; accounts.len()];
        let mut books_payments = vec![false; accounts.len()];
        for row in &rows {
            *currency_counts[row.account as usize].entry(row.currency).or_insert(0) += 1;
            // Rows are by day: the first one of an account is its earliest.
            account_earliest[row.account as usize].get_or_insert(row.day);
            books_payments[row.account as usize] |= is_payment_in(row, &categories);
        }

        let mut known: HashMap<u64, BalanceTrace> =
            database.balance_traces(None, today).into_iter().map(|trace| (trace.account_id, trace)).collect();
        let traces = accounts.iter().map(|id| known.remove(id)).collect();

        let links: HashMap<u64, Option<Timestamp>> =
            database.account_links.iter().map(|link| (link.account_id, link.last_sync)).collect();
        let last_read: Vec<Option<Timestamp>> = accounts.iter().map(|id| links.get(id).copied().flatten()).collect();
        let balance_told = accounts
            .iter()
            .zip(&last_read)
            .map(|(&id, read)| read.map(date_of).or_else(|| database.account(id)?.balance_date))
            .collect();
        let known_to =
            accounts.iter().zip(&last_read).map(|(&id, read)| known_to(database, id, *read, today)).collect();
        let originals = database.originals_of_copies();
        let bank_accounts = (0..)
            .zip(&accounts)
            .map(|(index, id)| {
                originals.get(id).and_then(|original| account_index.get(original)).copied().unwrap_or(index)
            })
            .collect();

        let mut analysis = Analysis {
            today,
            earliest: rows.first().map_or(today, |row| row.day),
            rows,
            assignments,
            categories,
            category_index,
            accounts,
            currency_counts,
            account_earliest,
            books_payments,
            account_info,
            traces,
            bank_accounts,
            last_read,
            balance_told,
            known_to,
            account_groups,
            salary: SalaryAnalysis::default(),
            plans: Vec::new(),
            account_plans: Vec::new(),
            group_plans: HashMap::new(),
            budgets: database.budgets.clone(),
            uncategorised,
            uncategorised_ungrouped,
            other_accounts,
            transfer_suggestions: group_suggestions(suggestions),
            depot_payment_suggestions,
            recurring: Vec::new(),
            planned: Plans::default(),
            linked_cards,
            shared_bills: HashMap::new(),
            returned_bills: HashMap::new(),
            card_returns: HashSet::new(),
            ahead,
            trade_depots,
            bill_cards,
            series_of: HashMap::new(),
            suggested_for: HashMap::new(),
            depots,
            depot_payment_rows,
        };

        let currency = analysis.report_currency(ReportScope::All);
        let payments = analysis.salary_payments(database, currency);
        analysis.salary = salary::detect(&payments, &database.report_settings.salary, today, currency);
        let anchor = analysis
            .salary
            .anchor
            .as_ref()
            .and_then(|anchor| Some((anchor, analysis.salary.candidates.get(anchor.candidate)?.pay_day)));
        // One plan per report cycle in use: every scope's periods follow
        // the one global salary, whichever account it arrives on.
        let mut plans: Vec<ScopePlan> = Vec::new();
        let mut plan_of = |mode: PeriodMode| -> u32 {
            if let Some(index) = plans.iter().position(|plan| plan.mode == mode) {
                return index as u32;
            }
            let plan = periods::build(mode, anchor, analysis.earliest, today);
            let gaps = analysis.history_gaps(&plan.periods);
            plans.push(ScopePlan { mode, periods: plan.periods, gaps, next_salary: plan.next_salary, next: plan.next });
            (plans.len() - 1) as u32
        };
        plan_of(database.scope_period_mode(ReportScope::All).mode);
        let account_plans: Vec<u32> = analysis
            .accounts
            .iter()
            .map(|&id| plan_of(database.scope_period_mode(ReportScope::Account(id)).mode))
            .collect();
        let group_plans: HashMap<u64, u32> = database
            .account_groups
            .iter()
            .map(|group| (group.id, plan_of(database.scope_period_mode(ReportScope::Group(group.id)).mode)))
            .collect();
        analysis.plans = plans;
        analysis.account_plans = account_plans;
        analysis.group_plans = group_plans;
        analysis.add_recurring(occurrences, database);
        let linked_cards = std::mem::take(&mut analysis.linked_cards);
        analysis.linked_cards = analysis.cards_once(linked_cards);
        analysis.returned_bills = analysis.find_returned_bills(database);
        analysis.card_returns = analysis.find_card_returns(database);
        analysis.shared_bills = analysis.share_bills(&analysis.linked_cards);
        analysis.planned = Plans::new(&Source {
            database,
            today,
            until: analysis.plans.iter().map(|plan| plan.next.end).max().unwrap_or(today),
            ibans: categoriser.own_ibans(),
            accounts: &analysis.accounts,
            banks: &analysis.bank_accounts,
            earliest: &analysis.account_earliest,
            other_accounts: &other_index,
            series: &analysis.recurring,
        });
        analysis
    }

    /// Per period of `periods`: the accounts (by index) whose history has a
    /// gap there, so its figures aren't whole: a checking account in regular
    /// use without any transaction between periods that have some (and the
    /// periods at the edges of such a gap, which have only part), and an
    /// account that received transfers before Kontofux knows its
    /// transactions (and the period they start in). One used now and then, or
    /// not any more, has no gap.
    fn history_gaps(&self, periods: &[Period]) -> Vec<Vec<u32>> {
        let mut gaps = vec![Vec::new(); periods.len()];
        let (Some(start), Some(end)) = (periods.first(), periods.last()) else { return gaps };
        let period_of = |day: Date| periods.partition_point(|period| period.end < day);
        let mut counts: HashMap<u32, Vec<u32>> = HashMap::new();
        for (index, info) in self.account_info.iter().enumerate() {
            if info.is_some_and(|info| info.account_type == AccountType::Checking) {
                counts.insert(index as u32, vec![0; periods.len()]);
            }
        }
        let mut before_history: HashSet<(usize, u32)> = HashSet::new();
        let mut period = 0;
        for row in self.rows_between(start.start, end.end) {
            while periods[period].end < row.day {
                period += 1;
            }
            if let Some(counts) = counts.get_mut(&row.account) {
                counts[period] += 1;
            }
            let Counterpart::Account(other) = row.counterpart else { continue };
            let known = self.account_earliest[other as usize];
            let depot = self.account_info[other as usize].is_some_and(|info| info.account_type == AccountType::Depot);
            let Some(first) = known.filter(|_| !depot) else { continue };
            if period < period_of(first) {
                before_history.insert((period, other));
                if periods.get(period_of(first)).is_some_and(|holds| holds.start < first) {
                    before_history.insert((period_of(first), other));
                }
            }
        }
        for (period, account) in before_history {
            gaps[period].push(account);
        }
        for (account, counts) in counts {
            let mut used: Vec<i128> = counts.iter().filter(|&&count| count > 0).map(|&count| count.into()).collect();
            if median(&mut used).is_none_or(|usual| usual < REGULAR_USE) {
                continue;
            }
            let first = counts.iter().position(|&count| count > 0).unwrap_or(0);
            let last = counts.iter().rposition(|&count| count > 0).unwrap_or(0);
            for period in (first..last).filter(|&period| counts[period] == 0) {
                for edge in [period - 1, period, period + 1] {
                    if !gaps[edge].contains(&account) {
                        gaps[edge].push(account);
                    }
                }
            }
        }
        gaps
    }

    /// Detects the recurring payments among `occurrences` and marks the
    /// rows of salaries and series.
    fn add_recurring(&mut self, occurrences: Vec<Occurrence>, database: &Database) {
        let (occurrences, copies) = recurring::without_copies(occurrences, &self.bank_accounts);
        let salary: HashSet<u64> = self
            .salary
            .anchor
            .as_ref()
            .map(|anchor| anchor.payments.iter().map(|p| p.transaction).collect())
            .unwrap_or_default();
        let settings = &database.report_settings;
        let paid: HashSet<u64> = salary.iter().map(|&id| copies.of(id)).collect();
        self.recurring =
            recurring::detect(occurrences, &settings.recurring, &settings.manual_recurring, self.today, &paid, &copies);
        let mut series_of: HashMap<u64, u32> = HashMap::new();
        for (index, detected) in self.recurring.iter_mut().enumerate() {
            detected.series.account = self.accounts[detected.account as usize];
            let category = detected.series.category.and_then(|id| self.category_index.get(&id));
            detected.series.saving =
                category.is_some_and(|&index| self.categories[index as usize].role == CategoryRole::Saving);
            for &transaction in &detected.series.transactions {
                series_of.insert(transaction, index as u32);
            }
        }
        for (copy, same) in &copies.same {
            if let Some(&index) = series_of.get(same) {
                series_of.insert(*copy, index);
            }
        }
        for row in &mut self.rows {
            row.series = series_of.get(&row.transaction).copied().unwrap_or(NONE);
            row.salary = salary.contains(&row.transaction);
        }
        self.series_of = series_of;
        // What may be missing: a booked payment to somebody else, no card
        // bill, and of an account kept twice only the copy that counts.
        let mut found = std::mem::take(&mut self.recurring);
        let is_open = |tx: &Transaction| {
            let may_be = |row: &&Row| {
                let excluded = row.category != NONE && self.node(row.category).role == CategoryRole::Excluded;
                !row.pending && row.series == NONE && !row.salary && !row.counterpart.is_transfer() && !excluded
            };
            // Asked for the few payments that fit.
            let row = self.rows.iter().find(|row| row.transaction == tx.id).filter(may_be);
            !copies.same.contains_key(&tx.id) && row.is_some_and(|row| row.bill == NONE)
        };
        let suggested = recurring::suggest(&mut found, database, &copies, self.today, is_open);
        self.recurring = found;
        self.suggested_for = suggested;
    }

    /// The incoming payments salary detection looks at (see
    /// `reports::salary`), by date: in `currency`, on checking accounts
    /// (any account if there is none), not between own accounts, and not
    /// filed under a category other than income.
    fn salary_payments(&self, database: &Database, currency: Currency) -> Vec<Payment> {
        let has_checking = database.accounts().any(|a| a.account_type == AccountType::Checking);
        let eligible_accounts: Vec<u64> = database
            .accounts()
            .filter(|a| !has_checking || a.account_type == AccountType::Checking)
            .map(|a| a.id)
            .collect();
        let mut payments: Vec<Payment> = database
            .transactions
            .iter()
            .filter(|tx| tx.amount.minor() > 0 && tx.amount.currency() == currency)
            .filter(|tx| !has_checking || eligible_accounts.contains(&tx.account_id))
            .filter_map(|tx| {
                let assignment = self.assignments.get(&tx.id)?;
                if assignment.transfer.is_some() {
                    return None;
                }
                let node = assignment.category_id.and_then(|id| self.category_index.get(&id)).map(|&i| self.node(i));
                if node.is_some_and(|node| node.role != CategoryRole::Income) {
                    return None;
                }
                let key = node.and_then(|node| node.builtin);
                let by_user = matches!(assignment.source, AssignmentSource::Manual { .. } | AssignmentSource::Rule(_));
                Payment::new(tx, self.today, Signals::of(tx, key, by_user))
            })
            .collect();
        payments.sort_by_key(|p| (p.date, p.transaction));
        payments
    }

    pub(super) fn node(&self, index: u32) -> &CategoryNode {
        &self.categories[index as usize]
    }

    /// Whether `row`, an entry of a credit card, is a payment to it.
    pub(super) fn is_card_payment(&self, row: &Row) -> bool {
        is_payment_in(row, &self.categories)
    }

    /// The day the analysis was made for.
    pub fn today(&self) -> Date {
        self.today
    }

    /// The periods `scope` follows (see `reports::scope`); an unknown
    /// group or account follows all accounts.
    pub(super) fn plan(&self, scope: ReportScope) -> &ScopePlan {
        let index = match scope {
            ReportScope::All => None,
            ReportScope::Group(id) => self.group_plans.get(&id).copied(),
            ReportScope::Account(id) => {
                self.accounts.iter().position(|&a| a == id).and_then(|index| self.account_plans.get(index).copied())
            }
        };
        &self.plans[index.unwrap_or(0) as usize]
    }

    /// How the periods of `scope` are laid out.
    pub fn period_mode(&self, scope: ReportScope) -> PeriodMode {
        self.plan(scope).mode
    }

    /// The report periods of `scope`, oldest first; the last is the
    /// current one (never empty).
    pub fn periods(&self, scope: ReportScope) -> &[Period] {
        &self.plan(scope).periods
    }

    /// The index of the current period of `scope` (holding today).
    pub fn current_period(&self, scope: ReportScope) -> usize {
        self.plan(scope).periods.len().saturating_sub(1)
    }

    /// The index of the period of `scope` holding `date`, if any.
    pub fn period_containing(&self, scope: ReportScope, date: Date) -> Option<usize> {
        let periods = self.periods(scope);
        let index = periods.partition_point(|period| period.end < date);
        periods.get(index).filter(|period| period.contains(date)).map(|_| index)
    }

    /// Salary detection's result (also outside salary mode, for the user
    /// to choose a salary).
    pub fn salary(&self) -> &SalaryAnalysis {
        &self.salary
    }

    /// When `scope` follows salary periods and there is a salary: when
    /// the next one is due.
    pub fn next_salary(&self, scope: ReportScope) -> Option<NextSalary> {
        self.plan(scope).next_salary
    }

    /// Which category transaction `id` counts under, and why, and whether
    /// it moved money between the user's accounts.
    pub fn assignment(&self, id: u64) -> Option<Assignment> {
        self.assignments.get(&id).copied()
    }

    /// Transactions that may be transfers between the user's accounts
    /// (the counterparty is named like an account holder, or the text
    /// says so), by payee, the most recent first: never automatic, the
    /// user confirms or rejects them. Leaves out transactions the user
    /// marked and payees the user rejected.
    pub fn transfer_suggestions(&self) -> &[TransferSuggestion] {
        &self.transfer_suggestions
    }

    /// Transactions that may be the payment of a securities account's
    /// purchase or sale (see `depot::cash`), the most recent first: never
    /// linked automatically, the user confirms or rejects them. Leaves out
    /// transactions that are transfers between own accounts already.
    pub fn depot_payment_suggestions(&self) -> &[DepotPaymentSuggestion] {
        &self.depot_payment_suggestions
    }

    /// Whether money moved to or from `counterpart` is saved: a savings,
    /// investment or securities account in Kontofux, or an account outside
    /// it the user keeps savings on.
    pub(super) fn is_savings(&self, counterpart: Counterpart) -> bool {
        match counterpart {
            Counterpart::Account(index) => self.account_info[index as usize].is_some_and(|info| {
                matches!(info.account_type, AccountType::Savings | AccountType::Investment | AccountType::Depot)
            }),
            Counterpart::Other(index) => self.other_accounts[index as usize].1 == OtherAccountKind::Savings,
            Counterpart::None | Counterpart::Unknown => false,
        }
    }

    /// `counterpart` as the public type.
    pub(super) fn public_counterpart(&self, counterpart: Counterpart) -> TransferCounterpart {
        match counterpart {
            Counterpart::Account(index) => TransferCounterpart::Account(self.accounts[index as usize]),
            Counterpart::Other(index) => TransferCounterpart::OtherAccount(self.other_accounts[index as usize].0),
            Counterpart::None | Counterpart::Unknown => TransferCounterpart::Unknown,
        }
    }

    /// The currency reports for `scope` use: the one most of its
    /// transactions are in (on a tie euro, then the first code), else that
    /// of most of its accounts, else euro.
    pub fn report_currency(&self, scope: ReportScope) -> Currency {
        let mask = self.scope_mask(scope);
        let mut counts: BTreeMap<Currency, usize> = BTreeMap::new();
        for (index, per_currency) in self.currency_counts.iter().enumerate() {
            if mask[index] {
                for (&currency, &count) in per_currency {
                    *counts.entry(currency).or_insert(0) += count;
                }
            }
        }
        if counts.is_empty() {
            for (index, info) in self.account_info.iter().enumerate() {
                if let Some(info) = info.filter(|_| mask[index]) {
                    *counts.entry(info.balance.currency()).or_insert(0) += 1;
                }
            }
        }
        counts
            .into_iter()
            .max_by_key(|&(currency, count)| (count, currency == Currency::EUR, std::cmp::Reverse(currency)))
            .map_or(Currency::EUR, |(currency, _)| currency)
    }

    /// How many transactions `scope` has, in any currency: none means
    /// there is nothing to report.
    pub fn transaction_count(&self, scope: ReportScope) -> usize {
        let mask = self.scope_mask(scope);
        self.currency_counts
            .iter()
            .enumerate()
            .filter(|&(index, _)| mask[index])
            .map(|(_, per_currency)| per_currency.values().sum::<usize>())
            .sum()
    }

    /// Per account index: whether it is in `scope`.
    pub(super) fn scope_mask(&self, scope: ReportScope) -> Vec<bool> {
        match scope {
            ReportScope::All => vec![true; self.accounts.len()],
            ReportScope::Group(id) => self.account_groups.iter().map(|&group| group == Some(id)).collect(),
            ReportScope::Account(id) => self.accounts.iter().map(|&account| account == id).collect(),
        }
    }

    /// The rows booked from `start` to `end`, inclusive.
    pub(super) fn rows_between(&self, start: Date, end: Date) -> &[Row] {
        let from = self.rows.partition_point(|row| row.day < start);
        let to = self.rows.partition_point(|row| row.day <= end);
        &self.rows[from..to.max(from)]
    }
}

/// The day up to which the entries and the balance of the account `id` are
/// known: the last its bank was asked on (`read`), else, if files brought any of
/// its entries, that of the newest entry or of the balance; that of the balance
/// alone without entries; today for one kept by hand.
fn known_to(database: &Database, id: u64, read: Option<Timestamp>, today: Date) -> Date {
    if let Some(read) = read {
        return date_of(read).min(today);
    }
    let balance = database.account(id).and_then(|account| account.balance_date);
    let entries = || database.transactions.iter().filter(|tx| tx.account_id == id);
    let known = match entries().map(|tx| tx.booking_date).max() {
        None => balance,
        Some(newest) if entries().any(|tx| tx.provenance.source != TransactionSource::Manual) => {
            Some(balance.map_or(newest, |balance| balance.max(newest)))
        }
        Some(_) => None,
    };
    known.map_or(today, |known| known.min(today))
}

/// Whether `row` is money in from the user's other accounts or of an excluded
/// category.
fn is_payment_in(row: &Row, categories: &[CategoryNode]) -> bool {
    let excluded = row.category != NONE && categories[row.category as usize].role == CategoryRole::Excluded;
    row.amount > 0 && (row.counterpart.is_transfer() || excluded)
}

/// The credit cards in Kontofux by the card schemes their names show, to
/// tell which a bill is for.
struct CardNames {
    /// Each card's id and schemes (none if its name shows none).
    cards: Vec<(u64, Vec<&'static str>)>,
}

/// Card schemes and how texts name them, normalised.
const CARD_SCHEMES: &[(&str, &[&str])] = &[
    ("amex", &["american express", "amex"]),
    ("visa", &["visa"]),
    ("mastercard", &["mastercard", "master card"]),
    ("diners", &["diners"]),
];

/// The schemes `text` (normalised) names, as whole words.
fn schemes(text: &str) -> Vec<&'static str> {
    let padded = format!(" {text} ");
    CARD_SCHEMES
        .iter()
        .filter(|(_, names)| names.iter().any(|name| padded.contains(&format!(" {name} "))))
        .map(|(scheme, _)| *scheme)
        .collect()
}

impl CardNames {
    fn new(database: &Database) -> Self {
        let cards = database
            .accounts()
            .filter(|account| account.account_type == AccountType::CreditCard)
            .map(|account| (account.id, schemes(&normalize_text(&account.name))))
            .collect();
        CardNames { cards }
    }

    /// The cards a bill `tx` may be for: those of the scheme its text names
    /// (or of an unknown one), else all; none if it names only schemes no
    /// card in Kontofux has. And whether that names them: a scheme of theirs,
    /// or no scheme and only one card.
    fn cards_of(&self, tx: &Transaction) -> (Vec<u64>, bool) {
        let text = [Some(tx.counterparty.as_str()), Some(tx.purpose.as_str()), tx.booking_text.as_deref()]
            .into_iter()
            .flatten()
            .map(normalize_text)
            .collect::<Vec<_>>()
            .join(" ");
        let named = schemes(&text);
        let fits = |own: &Vec<&str>| own.iter().any(|scheme| named.contains(scheme));
        let possible: Vec<&(u64, Vec<&str>)> =
            self.cards.iter().filter(|(_, own)| named.is_empty() || own.is_empty() || fits(own)).collect();
        let exact = if named.is_empty() { self.cards.len() == 1 } else { possible.iter().all(|(_, own)| fits(own)) };
        (possible.into_iter().map(|(id, _)| *id).collect(), exact)
    }
}

/// Every transaction's assignment, in database order, with transfers found
/// by pair matching (see `reports::transfers`) on top of those the user
/// marked or their IBAN shows, and the securities accounts that trades
/// found by their text may be with, by transaction id.
fn assign(
    database: &Database,
    categoriser: &Categoriser,
    signs: &mut SuggestionSigns,
) -> (Vec<Assignment>, HashMap<u64, Vec<u64>>) {
    let mut assigned: Vec<Assignment> = database.transactions.iter().map(|tx| categoriser.categorise(tx)).collect();
    let context = PairContext::new(database);
    let ibans = categoriser.own_ibans();
    // Categories counting as neither income nor spending (a card
    // statement), children by their top-level category's role.
    let roles: HashMap<u64, (Option<u64>, CategoryRole)> =
        database.categories.iter().map(|c| (c.id, (c.parent_id, c.role))).collect();
    let excluded = |id: u64| {
        let (parent, role) = roles.get(&id).copied().unwrap_or((None, CategoryRole::Spending));
        parent.and_then(|parent| roles.get(&parent)).map_or(role, |&(_, role)| role) == CategoryRole::Excluded
    };
    let (positions, candidates): (Vec<usize>, Vec<PairCandidate>) = database
        .transactions
        .iter()
        .enumerate()
        .filter_map(|(position, tx)| {
            let assignment = &assigned[position];
            let is_excluded = assignment.category_id.is_some_and(excluded);
            PairCandidate::of(tx, assignment.transfer.as_ref(), is_excluded, ibans, &context, signs)
                .map(|c| (position, c))
        })
        .unzip();
    for (out, incoming) in match_pairs(&candidates, ibans) {
        let (out, incoming) = (positions[out], positions[incoming]);
        for (own, other) in [(out, incoming), (incoming, out)] {
            let found = assigned[own].transfer.map_or(TransferFound::Pair, |transfer| transfer.found);
            let counterpart = TransferCounterpart::Account(database.transactions[other].account_id);
            assigned[own] = categoriser.as_transfer(assigned[own], Transfer { counterpart, found });
        }
    }
    assign_salaries_taken_back(database, &mut assigned);
    let trades = assign_securities_trades(database, &mut assigned);
    (assigned, trades)
}

/// Files money out under "Salary" that takes a salary back, so it lowers
/// income instead of counting as spending beside the salary paid again: to
/// the payer of a salary of the same amount at most 45 days apart, or with
/// a word for a reversal and the word for a salary ("Storno Gehalt") and a
/// salary's amount. Anything less sure stays spending ("Storno
/// Rentenversicherung"). The user's category, rule or mark wins.
fn assign_salaries_taken_back(database: &Database, assigned: &mut [Assignment]) {
    let Some(salary) = database.categories.iter().find(|c| c.builtin == Some(BuiltinCategory::Salary)) else {
        return;
    };
    let payer = |tx: &Transaction| -> Option<String> {
        match tx.counterparty_iban.as_deref().and_then(|iban| validate_any_iban(iban).ok()) {
            Some(iban) => Some(iban),
            None => Some(salary::name_key(&tx.counterparty)).filter(|name| !name.is_empty()),
        }
    };
    let salaries: Vec<(String, i64, Date)> = database
        .transactions
        .iter()
        .zip(assigned.iter())
        .filter(|(tx, assignment)| tx.amount.minor() > 0 && assignment.category_id == Some(salary.id))
        .filter_map(|(tx, _)| Some((payer(tx)?, tx.amount.minor(), tx.booking_date)))
        .collect();
    if salaries.is_empty() {
        return;
    }
    for (tx, assignment) in database.transactions.iter().zip(assigned.iter_mut()) {
        let automatic = matches!(assignment.source, AssignmentSource::Builtin(_) | AssignmentSource::Uncategorised);
        if tx.amount.minor() >= 0 || !automatic || assignment.transfer.is_some() || tx.transfer.is_some() {
            continue;
        }
        // A salary of this amount, at most 45 days apart, by `by` if given.
        let salary_like = |by: Option<&str>| {
            salaries.iter().any(|(payer, amount, date)| {
                by.is_none_or(|by| payer == by)
                    && *amount == -tx.amount.minor()
                    && date.days_until(tx.booking_date).abs() <= 45
            })
        };
        let words = normalize_text(&tx.purpose);
        let words: Vec<&str> = words.split(' ').collect();
        let reversal = words.iter().any(|word| REVERSAL_WORDS.iter().any(|start| word.starts_with(start)));
        let salary_word = words.iter().any(|word| SALARY_NAMES.contains(word));
        if salary_like(payer(tx).as_deref()) || (reversal && salary_word && salary_like(None)) {
            *assignment = Assignment {
                category_id: Some(salary.id),
                source: AssignmentSource::Builtin("salary-taken-back"),
                transfer: None,
            };
        }
    }
}

/// The words for a salary in a reversal's text (whole words).
const SALARY_NAMES: &[&str] = &["gehalt", "lohn", "bezuege", "besoldung", "salary", "payroll", "wages"];
/// Word beginnings of a payment taken back ("Stornierung").
const REVERSAL_WORDS: &[&str] = &["storno", "stornier", "rueckbuchung", "rueckruf", "reversal"];

/// Files transactions whose text shows a securities trade (see
/// `depot::SecuritiesTrades`) under "Savings & Investments" while there is a
/// securities account: money moved to or from it, also where it has no entry
/// to link the payment to (the bank gives only its holdings, or the trade is
/// older). The user's category, rule or mark wins, and so does any built-in
/// category but savings, and interest and dividends for a sale (a fund named
/// "… Dividende"). Returns the securities accounts each may be with, by
/// transaction id.
fn assign_securities_trades(database: &Database, assigned: &mut [Assignment]) -> HashMap<u64, Vec<u64>> {
    let mut found = HashMap::new();
    let Some(trades) = SecuritiesTrades::new(database) else { return found };
    let builtin = |id: u64| database.categories.iter().find(|category| category.id == id).and_then(|c| c.builtin);
    let savings =
        database.categories.iter().find(|category| category.builtin == Some(BuiltinCategory::SavingsInvestments));
    let Some(savings) = savings else { return found };
    for (tx, assignment) in database.transactions.iter().zip(assigned) {
        let automatic = matches!(assignment.source, AssignmentSource::Builtin(_) | AssignmentSource::Uncategorised);
        if !automatic || assignment.transfer.is_some() || tx.transfer.is_some() {
            continue;
        }
        let Some(trade) = trades.trade(tx) else { continue };
        let category = assignment.category_id.and_then(builtin);
        let overridden = match category {
            None | Some(BuiltinCategory::SavingsInvestments) => true,
            Some(BuiltinCategory::InterestDividends) => trade.sale,
            Some(_) => false,
        };
        if overridden {
            *assignment =
                Assignment { category_id: Some(savings.id), source: AssignmentSource::SecuritiesTrade, transfer: None };
            found.insert(tx.id, trade.depots);
        }
    }
    found
}
